//! Review notes on a live app (`PYLON_CLOUD_REVIEW`).
//!
//! When the control plane sets `PYLON_CLOUD_REVIEW` to the URL review notes
//! go to, the SSR host adds `<script src="/_pylon/review-loader.js" async>`
//! before `</body>` (`buildCloudReviewChunk` in
//! `packages/functions/src/ssr-runtime.ts`), and this module serves:
//!
//! - `GET /_pylon/review-loader.js`: a few hundred bytes that do nothing for
//!   a visitor. Only a tab holding a review pass loads the toolbar.
//! - `GET /_pylon/review.js`: the toolbar (built from
//!   `packages/functions/src/review/`, embedded from `assets/review/`).
//! - `POST /_pylon/review/notes` and `POST /_pylon/review/shots` (a JPEG): same-origin
//!   proxies. Each checks the request came from a page of this app, holds the
//!   body to the contract's limits, sets `origin` to the address the app was
//!   served on, and forwards it to the target (shots to the target with its
//!   last path segment replaced by `uploadReviewShot`). The pass is opaque
//!   here; the target verifies it. Nothing secret is added.
//!
//! Without the env var every path here falls through to a 404, so an app that
//! has not turned review notes on exposes nothing.
//!
//! The contract: stack0-apps `apps/board/docs/review-notes.md`.

use super::respond;
use crate::http_transport::{Header, Method, Request, Response};
use std::io::Read;
use std::sync::OnceLock;
use std::time::Duration;

pub(crate) const LOADER_PATH: &str = "/_pylon/review-loader.js";
pub(crate) const TOOLBAR_PATH: &str = "/_pylon/review.js";
pub(crate) const NOTES_PATH: &str = "/_pylon/review/notes";
pub(crate) const SHOTS_PATH: &str = "/_pylon/review/shots";

const LOADER_SOURCE: &str = include_str!("../../assets/review/review-loader.js");
const TOOLBAR_SOURCE: &str = include_str!("../../assets/review/review.js");
const VERSION_PLACEHOLDER: &str = "__PYLON_REVIEW_VERSION__";

/// The contract's limits. The toolbar holds to them too; these are the gate.
pub(crate) const MAX_NOTES_BODY: usize = 256 * 1024;
pub(crate) const MAX_SHOT_BODY: usize = 3 * 1024 * 1024;
const MAX_NOTES: usize = 50;
const MAX_COMMENT: usize = 2000;
const MAX_TEXT: usize = 300;
const MAX_HTML: usize = 2000;
const MAX_GROUP_ELEMENTS: usize = 20;
const MAX_CONSOLE_ERRORS: usize = 20;
const MAX_CONSOLE_ERROR: usize = 500;
const MAX_PASS: usize = 8192;
/// What the target may answer with, read back to the toolbar.
const MAX_RESPONSE: u64 = 256 * 1024;
const FORWARD_TIMEOUT: Duration = Duration::from_secs(10);
/// A shot is a JPEG of up to 2 MB, base64; give its upload longer.
const SHOT_FORWARD_TIMEOUT: Duration = Duration::from_secs(30);

/// `PYLON_CLOUD_REVIEW` when review notes are on: an https URL, or http on a
/// loopback host for local testing. Anything else turns the feature off.
pub(crate) fn target() -> Option<String> {
    target_from(std::env::var("PYLON_CLOUD_REVIEW").ok().as_deref())
}

pub(crate) fn target_from(value: Option<&str>) -> Option<String> {
    let raw = value?.trim();
    if raw.is_empty() {
        return None;
    }
    let lower = raw.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("https://") {
        return (!rest.is_empty() && !rest.starts_with('/')).then(|| raw.to_string());
    }
    if let Some(rest) = lower.strip_prefix("http://") {
        let host = rest.split(['/', '?', '#']).next().unwrap_or("");
        let name = host.rsplit_once(':').map(|(h, _)| h).unwrap_or(host);
        if matches!(name, "localhost" | "127.0.0.1" | "[::1]") || host == "[::1]" {
            return Some(raw.to_string());
        }
    }
    None
}

/// The shot upload URL: the notes URL with its last path segment (the
/// function name) replaced by `uploadReviewShot`.
pub(crate) fn shots_target(notes_target: &str) -> String {
    let (base, query) = match notes_target.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (notes_target, None),
    };
    let trimmed = base.trim_end_matches('/');
    let replaced = match trimmed.rsplit_once('/') {
        Some((head, last))
            if !last.is_empty()
                && head.contains("://")
                && head.split("://").nth(1).is_some_and(|h| !h.is_empty()) =>
        {
            format!("{head}/uploadReviewShot")
        }
        _ => format!("{trimmed}/uploadReviewShot"),
    };
    match query {
        Some(q) => format!("{replaced}?{q}"),
        None => replaced,
    }
}

fn header<'a>(request: &'a Request, name: &str) -> Option<&'a str> {
    request
        .headers()
        .iter()
        .find(|h| h.field.as_str().eq_ignore_ascii_case(name))
        .map(|h| h.value.as_str())
}

/// The origin the app was served on, from the forwarding headers: the
/// forwarded host and scheme behind a proxy, else the Host (http only for a
/// loopback host).
pub(crate) fn served_origin(
    host: Option<&str>,
    forwarded_host: Option<&str>,
    forwarded_proto: Option<&str>,
) -> Option<String> {
    let host = forwarded_host
        .or(host)
        .map(|h| h.split(',').next().unwrap_or("").trim())
        .filter(|h| !h.is_empty())?;
    if host.contains(['/', ' ', '@', '\\']) {
        return None;
    }
    let scheme = match forwarded_proto.map(|p| {
        p.split(',')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase()
    }) {
        Some(p) if p == "http" || p == "https" => p,
        _ => {
            if super::is_loopback_host(&host.to_ascii_lowercase()) {
                "http".to_string()
            } else {
                "https".to_string()
            }
        }
    };
    Some(format!("{scheme}://{}", host.to_ascii_lowercase()))
}

/// A request from a page of this app: its Origin is the origin the app was
/// served on. A missing Origin is refused; browsers send one on every POST.
pub(crate) fn same_origin(origin_header: Option<&str>, served: &str) -> bool {
    match origin_header {
        Some(o) => o.trim().trim_end_matches('/').eq_ignore_ascii_case(served),
        None => false,
    }
}

fn str_within(value: &serde_json::Value, max_chars: usize) -> bool {
    match value {
        serde_json::Value::Null => true,
        serde_json::Value::String(s) => s.chars().count() <= max_chars,
        _ => false,
    }
}

/// One note against the contract: enums, text lengths, list sizes.
fn check_note(note: &serde_json::Value) -> Result<(), String> {
    let n = note.as_object().ok_or("Each note must be a JSON object.")?;
    let too_long = || Err("A note is longer than a review allows.".to_string());
    let comment_ok = n.get("comment").is_some_and(|c| {
        c.as_str().is_some_and(|s| !s.trim().is_empty()) && str_within(c, MAX_COMMENT)
    });
    if !comment_ok {
        return Err("Each note needs a comment of at most 2,000 characters.".into());
    }
    let one_of = |key: &str, allowed: &[&str]| {
        n.get(key)
            .is_none_or(|v| v.is_null() || v.as_str().is_some_and(|s| allowed.contains(&s)))
    };
    if !one_of("kind", &["element", "text", "group", "area"])
        || !one_of("intent", &["fix", "change", "question", "approve"])
        || !one_of("severity", &["blocking", "important", "suggestion"])
    {
        return Err("A note has an unknown kind, intent or severity.".into());
    }
    for (key, max) in [
        ("text", MAX_TEXT),
        ("nearbyText", MAX_TEXT),
        ("selectedText", MAX_TEXT),
        ("html", MAX_HTML),
        ("selector", MAX_HTML),
        ("elementPath", MAX_HTML),
        ("fullPath", MAX_HTML),
        ("url", MAX_HTML),
        ("element", 100),
        ("reactComponents", 500),
        ("shotId", 200),
        ("shotError", 200),
    ] {
        if n.get(key).is_some_and(|v| !str_within(v, max)) {
            return too_long();
        }
    }
    let small_map = |key: &str| {
        n.get(key).is_none_or(|v| {
            v.is_null()
                || v.as_object().is_some_and(|m| {
                    m.len() <= 16
                        && m.iter()
                            .all(|(k, v)| k.len() <= 100 && str_within(v, 500) && !v.is_null())
                })
        })
    };
    if !small_map("attributes") || !small_map("accessibility") {
        return too_long();
    }
    if n.get("cssClasses").is_some_and(|v| {
        !v.as_array()
            .is_some_and(|a| a.len() <= 20 && a.iter().all(|c| c.is_string() && str_within(c, 100)))
    }) {
        return too_long();
    }
    if let Some(elements) = n.get("elements").filter(|v| !v.is_null()) {
        let list = elements.as_array().ok_or("elements must be a list.")?;
        if list.len() > MAX_GROUP_ELEMENTS {
            return Err(format!(
                "A group note holds at most {MAX_GROUP_ELEMENTS} elements."
            ));
        }
        for e in list {
            let e = e
                .as_object()
                .ok_or("Each grouped element must be a JSON object.")?;
            let ok = e.get("element").is_none_or(|v| str_within(v, 100))
                && e.get("elementPath").is_none_or(|v| str_within(v, MAX_HTML))
                && e.get("selector").is_none_or(|v| str_within(v, MAX_HTML))
                && e.get("text").is_none_or(|v| str_within(v, MAX_TEXT));
            if !ok {
                return too_long();
            }
        }
    }
    Ok(())
}

/// Holds a notes body to the contract and sets its `origin`.
pub(crate) fn prepare_notes(body: &[u8], origin: &str) -> Result<Vec<u8>, String> {
    let mut value: serde_json::Value =
        serde_json::from_slice(body).map_err(|_| "The notes are not valid JSON.".to_string())?;
    let obj = value
        .as_object_mut()
        .ok_or("The notes must be a JSON object.")?;
    match obj.get("pass") {
        Some(serde_json::Value::String(p)) if !p.is_empty() && p.len() <= MAX_PASS => {}
        _ => return Err("The review pass is missing. Open the app again from Stack0.".into()),
    }
    let notes = obj
        .get("notes")
        .and_then(|n| n.as_array())
        .ok_or("There are no notes to send.")?;
    if notes.is_empty() {
        return Err("There are no notes to send.".into());
    }
    if notes.len() > MAX_NOTES {
        return Err(format!("A review holds at most {MAX_NOTES} notes."));
    }
    for note in notes {
        check_note(note)?;
    }
    if let Some(errors) = obj.get("consoleErrors") {
        let list = errors.as_array().ok_or("consoleErrors must be a list.")?;
        if list.len() > MAX_CONSOLE_ERRORS
            || !list
                .iter()
                .all(|e| e.is_string() && str_within(e, MAX_CONSOLE_ERROR))
        {
            return Err("Too many or too long console errors.".into());
        }
    }
    if obj.get("userAgent").is_some_and(|u| !str_within(u, 500)) {
        return Err("The user agent is too long.".into());
    }
    // The client's own idea of its origin never counts.
    obj.insert(
        "origin".into(),
        serde_json::Value::String(origin.to_string()),
    );
    serde_json::to_vec(&value).map_err(|_| "The notes could not be sent.".to_string())
}

/// Holds a shot upload to the contract and sets its `origin`.
pub(crate) fn prepare_shot(body: &[u8], origin: &str) -> Result<Vec<u8>, String> {
    let mut value: serde_json::Value = serde_json::from_slice(body)
        .map_err(|_| "The screenshot is not valid JSON.".to_string())?;
    let obj = value
        .as_object_mut()
        .ok_or("The screenshot must be a JSON object.")?;
    match obj.get("pass") {
        Some(serde_json::Value::String(p)) if !p.is_empty() && p.len() <= MAX_PASS => {}
        _ => return Err("The review pass is missing. Open the app again from Stack0.".into()),
    }
    if !obj
        .get("n")
        .and_then(|n| n.as_u64())
        .is_some_and(|n| (1..=10_000).contains(&n))
    {
        return Err("The screenshot has no note number.".into());
    }
    let image = obj
        .get("image")
        .and_then(|i| i.as_str())
        .ok_or("The screenshot is missing.")?;
    // The toolbar makes JPEGs and Board stores only JPEGs.
    if !image.starts_with("data:image/jpeg;base64,") {
        return Err("The screenshot must be a JPEG data URL.".into());
    }
    obj.insert(
        "origin".into(),
        serde_json::Value::String(origin.to_string()),
    );
    serde_json::to_vec(&value).map_err(|_| "The screenshot could not be sent.".to_string())
}

fn json_response(status: u16, body: String) -> Response<std::io::Cursor<Vec<u8>>> {
    let mut resp = Response::from_data(body.into_bytes()).with_status_code(status);
    for (name, value) in [
        ("Content-Type", "application/json; charset=utf-8"),
        ("Cache-Control", "no-store"),
        ("X-Content-Type-Options", "nosniff"),
    ] {
        if let Ok(h) = Header::from_bytes(name, value) {
            resp = resp.with_header(h);
        }
    }
    resp
}

fn error_response(status: u16, message: &str) -> Response<std::io::Cursor<Vec<u8>>> {
    json_response(
        status,
        serde_json::json!({ "error": { "message": message } }).to_string(),
    )
}

/// `GET /_pylon/review-loader.js` and `/_pylon/review.js`.
pub(crate) fn serve_asset(request: Request, path: &str, query: Option<&str>) {
    if !matches!(request.method(), Method::Get | Method::Head) {
        let _ = respond(request, error_response(405, "Use GET."));
        return;
    }
    static LOADER: OnceLock<String> = OnceLock::new();
    let version = env!("CARGO_PKG_VERSION");
    let (body, cache): (&str, &str) = if path == LOADER_PATH {
        (
            LOADER
                .get_or_init(|| LOADER_SOURCE.replace(VERSION_PLACEHOLDER, version))
                .as_str(),
            // Short: a new runtime's loader points at its own toolbar version.
            "public, max-age=300",
        )
    } else {
        let current = query.is_some_and(|q| q.split('&').any(|kv| kv == format!("v={version}")));
        (
            TOOLBAR_SOURCE,
            if current {
                "public, max-age=31536000, immutable"
            } else {
                "no-cache"
            },
        )
    };
    let mut resp = Response::from_data(body.as_bytes().to_vec()).with_status_code(200);
    for (name, value) in [
        ("Content-Type", "text/javascript; charset=utf-8"),
        ("Cache-Control", cache),
        ("X-Content-Type-Options", "nosniff"),
    ] {
        if let Ok(h) = Header::from_bytes(name, value) {
            resp = resp.with_header(h);
        }
    }
    let _ = respond(request, resp);
}

/// `POST /_pylon/review/notes` and `/_pylon/review/shots`: check, then forward.
pub(crate) fn serve_proxy(mut request: Request, path: &str, notes_target: &str) {
    if *request.method() != Method::Post {
        let _ = respond(request, error_response(405, "Use POST."));
        return;
    }
    let served = served_origin(
        header(&request, "Host"),
        header(&request, "X-Forwarded-Host"),
        header(&request, "X-Forwarded-Proto"),
    );
    let Some(served) = served else {
        let _ = respond(request, error_response(400, "The request has no host."));
        return;
    };
    if !same_origin(header(&request, "Origin"), &served) {
        let _ = respond(
            request,
            error_response(
                403,
                "Review notes can only be sent from a page of this app.",
            ),
        );
        return;
    }
    let shots = path == SHOTS_PATH;
    let max = if shots { MAX_SHOT_BODY } else { MAX_NOTES_BODY };
    let mut body = Vec::new();
    if request
        .as_reader()
        .take(max as u64 + 1)
        .read_to_end(&mut body)
        .is_err()
    {
        let _ = respond(
            request,
            error_response(400, "The request could not be read."),
        );
        return;
    }
    if body.len() > max {
        let what = if shots { "The screenshot" } else { "The notes" };
        let _ = respond(
            request,
            error_response(413, &format!("{what} are too large to send.")),
        );
        return;
    }
    let prepared = if shots {
        prepare_shot(&body, &served)
    } else {
        prepare_notes(&body, &served)
    };
    let forward = match prepared {
        Ok(b) => b,
        Err(message) => {
            let _ = respond(request, error_response(400, &message));
            return;
        }
    };
    let url = if shots {
        shots_target(notes_target)
    } else {
        notes_target.to_string()
    };
    let timeout = if shots {
        SHOT_FORWARD_TIMEOUT
    } else {
        FORWARD_TIMEOUT
    };
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(5))
        .timeout(timeout)
        .redirects(0)
        .build();
    let result = agent
        .post(&url)
        .set("Content-Type", "application/json")
        .send_bytes(&forward);
    let (status, text) = match result {
        Ok(resp) => (resp.status(), read_limited(resp)),
        Err(ureq::Error::Status(code, resp)) => (code, read_limited(resp)),
        Err(e) => {
            tracing::warn!("[review] forwarding {path} failed: {e}");
            let _ = respond(
                request,
                error_response(502, "The notes could not reach Stack0. Try again."),
            );
            return;
        }
    };
    // Board answers JSON; anything else becomes a plain error the toolbar can show.
    let body = match text {
        Some(t) if serde_json::from_str::<serde_json::Value>(&t).is_ok() => t,
        _ => serde_json::json!({ "error": { "message": "Stack0 gave an answer the toolbar could not read. Try again." } }).to_string(),
    };
    let _ = respond(request, json_response(status, body));
}

fn read_limited(resp: ureq::Response) -> Option<String> {
    let mut buf = String::new();
    resp.into_reader()
        .take(MAX_RESPONSE)
        .read_to_string(&mut buf)
        .ok()?;
    Some(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_needs_https_or_loopback_http() {
        assert_eq!(
            target_from(Some("https://board.stack0.dev/api/fn/submitReviewNotes")).as_deref(),
            Some("https://board.stack0.dev/api/fn/submitReviewNotes")
        );
        assert_eq!(
            target_from(Some(" http://localhost:4321/api/fn/x ")).as_deref(),
            Some("http://localhost:4321/api/fn/x")
        );
        assert_eq!(
            target_from(Some("http://127.0.0.1/api/fn/x")).as_deref(),
            Some("http://127.0.0.1/api/fn/x")
        );
        assert!(target_from(Some("http://board.stack0.dev/api/fn/x")).is_none());
        assert!(target_from(Some("https:///nohost")).is_none());
        assert!(target_from(Some("javascript:alert(1)")).is_none());
        assert!(target_from(Some("")).is_none());
        assert!(target_from(None).is_none());
    }

    #[test]
    fn shots_go_to_the_upload_function_beside_the_notes_function() {
        assert_eq!(
            shots_target("https://board.stack0.dev/api/fn/submitReviewNotes"),
            "https://board.stack0.dev/api/fn/uploadReviewShot"
        );
        assert_eq!(
            shots_target("https://board.stack0.dev/api/fn/submitReviewNotes/"),
            "https://board.stack0.dev/api/fn/uploadReviewShot"
        );
        assert_eq!(
            shots_target("https://b.test/api/fn/submitReviewNotes?x=1"),
            "https://b.test/api/fn/uploadReviewShot?x=1"
        );
    }

    #[test]
    fn served_origin_prefers_the_forwarded_host_and_scheme() {
        assert_eq!(
            served_origin(Some("app.fly.dev"), Some("Shop.Example.com"), Some("https")).as_deref(),
            Some("https://shop.example.com")
        );
        assert_eq!(
            served_origin(Some("app.example.com"), None, None).as_deref(),
            Some("https://app.example.com")
        );
        assert_eq!(
            served_origin(Some("localhost:4321"), None, None).as_deref(),
            Some("http://localhost:4321")
        );
        assert!(served_origin(None, None, None).is_none());
        assert!(served_origin(Some("evil.com/path"), None, None).is_none());
    }

    #[test]
    fn only_the_apps_own_origin_may_post() {
        assert!(same_origin(
            Some("https://shop.example.com"),
            "https://shop.example.com"
        ));
        assert!(same_origin(
            Some("HTTPS://SHOP.EXAMPLE.COM/"),
            "https://shop.example.com"
        ));
        assert!(!same_origin(
            Some("https://evil.com"),
            "https://shop.example.com"
        ));
        assert!(!same_origin(Some("null"), "https://shop.example.com"));
        assert!(!same_origin(None, "https://shop.example.com"));
    }

    fn note(comment: &str) -> serde_json::Value {
        serde_json::json!({ "n": 1, "kind": "element", "comment": comment, "intent": "fix", "severity": "important", "url": "/", "element": "button", "selector": "button", "elementPath": "button", "fullPath": "html > body > button", "text": "Go", "html": "<button>Go</button>", "cssClasses": ["cta"], "attributes": { "data-testid": "go" }, "accessibility": {}, "elements": null })
    }

    #[test]
    fn notes_get_the_served_origin_whatever_the_client_said() {
        let body = serde_json::json!({ "pass": "a.b", "origin": "https://evil.com", "notes": [note("Fix it")], "consoleErrors": [], "userAgent": "ua" });
        let out: serde_json::Value = serde_json::from_slice(
            &prepare_notes(body.to_string().as_bytes(), "https://shop.example.com").unwrap(),
        )
        .unwrap();
        assert_eq!(out["origin"], "https://shop.example.com");
        assert_eq!(out["notes"][0]["comment"], "Fix it");
    }

    #[test]
    fn notes_are_held_to_the_limits() {
        let base = |notes: Vec<serde_json::Value>| {
            serde_json::json!({ "pass": "a.b", "notes": notes }).to_string()
        };
        assert!(prepare_notes(base(vec![]).as_bytes(), "https://a.test").is_err());
        assert!(prepare_notes(base(vec![note("x"); 51]).as_bytes(), "https://a.test").is_err());
        assert!(prepare_notes(
            base(vec![note(&"x".repeat(2001))]).as_bytes(),
            "https://a.test"
        )
        .is_err());
        assert!(prepare_notes(base(vec![note("  ")]).as_bytes(), "https://a.test").is_err());
        let mut long_text = note("ok");
        long_text["text"] = serde_json::Value::String("t".repeat(301));
        assert!(prepare_notes(base(vec![long_text]).as_bytes(), "https://a.test").is_err());
        let no_pass = serde_json::json!({ "notes": [note("ok")] }).to_string();
        assert!(prepare_notes(no_pass.as_bytes(), "https://a.test").is_err());
        let errors = serde_json::json!({ "pass": "a.b", "notes": [note("ok")], "consoleErrors": vec!["e"; 21] }).to_string();
        assert!(prepare_notes(errors.as_bytes(), "https://a.test").is_err());
        assert!(prepare_notes(b"not json", "https://a.test").is_err());
        let mut bad_intent = note("ok");
        bad_intent["intent"] = serde_json::Value::String("delete-everything".into());
        assert!(prepare_notes(base(vec![bad_intent]).as_bytes(), "https://a.test").is_err());
        let mut big_group = note("ok");
        big_group["kind"] = "group".into();
        big_group["elements"] = serde_json::json!(vec![
            serde_json::json!({ "element": "a", "selector": "a", "text": "" });
            21
        ]);
        assert!(prepare_notes(base(vec![big_group]).as_bytes(), "https://a.test").is_err());
        let mut many_attrs = note("ok");
        many_attrs["attributes"] = serde_json::Value::Object(
            (0..17)
                .map(|i| (format!("data-{i}"), serde_json::Value::String("x".into())))
                .collect(),
        );
        assert!(prepare_notes(base(vec![many_attrs]).as_bytes(), "https://a.test").is_err());
        let mut long_quote = note("ok");
        long_quote["selectedText"] = serde_json::Value::String("q".repeat(301));
        assert!(prepare_notes(base(vec![long_quote]).as_bytes(), "https://a.test").is_err());
        assert!(prepare_notes(base(vec![note("ok")]).as_bytes(), "https://a.test").is_ok());
    }

    #[test]
    fn shots_must_be_an_image_data_url_with_a_note_number() {
        let ok =
            serde_json::json!({ "pass": "a.b", "n": 3, "image": "data:image/jpeg;base64,AAAA" })
                .to_string();
        let out: serde_json::Value =
            serde_json::from_slice(&prepare_shot(ok.as_bytes(), "https://a.test").unwrap())
                .unwrap();
        assert_eq!(out["origin"], "https://a.test");
        let html =
            serde_json::json!({ "pass": "a.b", "n": 3, "image": "data:text/html;base64,AAAA" })
                .to_string();
        assert!(prepare_shot(html.as_bytes(), "https://a.test").is_err());
        let png =
            serde_json::json!({ "pass": "a.b", "n": 3, "image": "data:image/png;base64,AAAA" })
                .to_string();
        assert!(prepare_shot(png.as_bytes(), "https://a.test").is_err());
        let no_n = serde_json::json!({ "pass": "a.b", "image": "data:image/jpeg;base64,AAAA" })
            .to_string();
        assert!(prepare_shot(no_n.as_bytes(), "https://a.test").is_err());
        let no_pass =
            serde_json::json!({ "n": 1, "image": "data:image/jpeg;base64,AAAA" }).to_string();
        assert!(prepare_shot(no_pass.as_bytes(), "https://a.test").is_err());
    }

    #[test]
    fn the_loader_names_this_runtimes_toolbar() {
        let loader = LOADER_SOURCE.replace(VERSION_PLACEHOLDER, env!("CARGO_PKG_VERSION"));
        assert!(loader.contains(&format!(
            "/_pylon/review.js?v={}",
            env!("CARGO_PKG_VERSION")
        )));
        assert!(loader.contains("stack0_review"));
        assert!(!TOOLBAR_SOURCE.is_empty());
    }
}
