//! Removes credentials from the values and messages that a trace stores.
//!
//! A credential is recognized by where it is or how it is built:
//!
//! - a field whose name says it holds one (`token`, `clientSecret`, ...);
//! - a query or fragment parameter of a URL with such a name (`sig`,
//!   `X-Amz-Signature`, ...), and the user and password of a URL;
//! - a signed token: parts separated by dots, one of which is the base64url
//!   JSON of its claims. Shard tickets, sync tokens and JWTs have this form;
//! - a Pylon API key (`pk.key_...`).
//!
//! An opaque credential in a field with another name, or in the path of a
//! URL, looks like any other text and stays.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde_json::Value;
use url::Url;

const REDACTED: &str = "[redacted]";
/// The replacement inside a URL, where brackets would be percent-encoded.
const REDACTED_IN_URL: &str = "redacted";
const REDACTED_API_KEY: &str = "[redacted API key]";

/// A query parameter can hold another URL, and a string can hold JSON text.
/// Text nested deeper than this is dropped.
const MAX_TEXT_NESTING: usize = 4;

/// Endings of the names of fields that hold a credential. Compared with the
/// letters and digits of the name in lowercase, without a plural `s`, so
/// `access_token`, `accessToken` and `X-Access-Token` match `token`.
const SECRET_NAME_ENDINGS: &[&str] = &[
    "token",
    "ticket",
    "secret",
    "password",
    "passwd",
    "passphrase",
    "passcode",
    "passwordhash",
    "tokenhash",
    "credential",
    "signature",
    "apikey",
    "secretkey",
    "privatekey",
    "accesskey",
    "signingkey",
    "encryptionkey",
    "authorization",
    "cookie",
    "sessionid",
    "magiccode",
    "backupcode",
    "recoverycode",
    "verificationcode",
];

/// Names that hold a credential only as the whole name.
const SECRET_NAMES: &[&str] = &["sig", "jwt", "otp", "totp", "pin", "hmac", "bearer"];

/// Query parameters that hold a credential in a URL, where the same name as
/// a field of a value is usually ordinary data.
const SECRET_PARAMS: &[&str] = &["code", "key", "auth"];

fn normalized(name: &str) -> String {
    let mut name: String = name
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if name.ends_with('s') {
        name.pop();
    }
    name
}

fn is_secret_name(name: &str) -> bool {
    let name = normalized(name);
    SECRET_NAMES.contains(&name.as_str())
        || SECRET_NAME_ENDINGS.iter().any(|end| name.ends_with(end))
}

fn is_secret_param(name: &str) -> bool {
    is_secret_name(name) || SECRET_PARAMS.contains(&normalized(name).as_str())
}

/// `value` without credentials.
pub(crate) fn redact_value(value: Value) -> Value {
    redact_value_at(value, 0)
}

/// `text` without credentials.
pub(crate) fn redact_text(text: &str) -> String {
    redact_text_at(text, 0)
}

fn redact_value_at(value: Value, nesting: usize) -> Value {
    match value {
        Value::String(text) => Value::String(redact_text_at(&text, nesting)),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| redact_value_at(item, nesting))
                .collect(),
        ),
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(name, value)| {
                    let value = if is_secret_name(&name) {
                        redact_all(&name, value)
                    } else {
                        redact_value_at(value, nesting)
                    };
                    (name, value)
                })
                .collect(),
        ),
        other => other,
    }
}

/// The value of a field that holds a credential. A number under a token name
/// is a count (`max_tokens`) and stays.
fn redact_all(name: &str, value: Value) -> Value {
    match value {
        Value::String(text) if text.contains("pk.key_") => Value::String(REDACTED_API_KEY.into()),
        Value::String(text) if text.is_empty() => Value::String(text),
        Value::String(_) => Value::String(REDACTED.into()),
        Value::Number(_) if !normalized(name).ends_with("token") => Value::String(REDACTED.into()),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| redact_all(name, item))
                .collect(),
        ),
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(field, value)| (field, redact_all(name, value)))
                .collect(),
        ),
        other => other,
    }
}

fn redact_text_at(text: &str, nesting: usize) -> String {
    if text.contains("pk.key_") {
        return REDACTED_API_KEY.into();
    }
    if nesting > MAX_TEXT_NESTING {
        return REDACTED.into();
    }
    if text.trim_start().starts_with(['{', '[']) {
        if let Ok(value) = serde_json::from_str::<Value>(text) {
            let redacted = redact_value_at(value.clone(), nesting + 1);
            return if redacted == value {
                text.to_owned()
            } else {
                redacted.to_string()
            };
        }
    }
    let text = replace_pieces(
        text,
        |c| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')),
        |piece| is_signed_token(piece).then(|| REDACTED.into()),
    );
    replace_pieces(
        &text,
        |c| c.is_whitespace() || matches!(c, '"' | '<' | '>' | '`'),
        |piece| redact_url(piece, nesting),
    )
}

/// Split `text` at the separators and replace the pieces for which `replace`
/// returns a text. Everything else stays as it is.
fn replace_pieces(
    text: &str,
    separator: impl Fn(char) -> bool,
    replace: impl Fn(&str) -> Option<String>,
) -> String {
    let mut out = String::with_capacity(text.len());
    let push = |piece: &str, out: &mut String| match replace(piece) {
        Some(new) => out.push_str(&new),
        None => out.push_str(piece),
    };
    let mut start = 0;
    for (at, c) in text.char_indices().filter(|(_, c)| separator(*c)) {
        push(&text[start..at], &mut out);
        out.push(c);
        start = at + c.len_utf8();
    }
    push(&text[start..], &mut out);
    out
}

/// Whether `piece` has the form of a signed token: two or more parts, and
/// one of them is the base64url of a JSON object.
fn is_signed_token(piece: &str) -> bool {
    piece.contains('.')
        && piece.split('.').any(|part| {
            URL_SAFE_NO_PAD
                .decode(part)
                .is_ok_and(|json| serde_json::from_slice::<serde_json::Map<_, _>>(&json).is_ok())
        })
}

/// `piece` without the credentials of its URL, or `None` when it has none.
/// A piece with no scheme is read as a path on the app's own host, and one
/// with parameters only as a form body.
fn redact_url(piece: &str, nesting: usize) -> Option<String> {
    if !piece.contains(['?', '#']) && !piece.contains("://") {
        return piece
            .contains('=')
            .then(|| redact_params(piece, nesting))
            .flatten();
    }
    let (mut url, relative) = match Url::parse(piece) {
        Ok(url) => (url, false),
        Err(_) => {
            let base = Url::parse("http://relative.invalid/").ok()?;
            (base.join(piece).ok()?, true)
        }
    };
    let mut changed = false;
    if !url.username().is_empty() || url.password().is_some() {
        // A URL without a host cannot carry either, so these cannot fail.
        let _ = url.set_password(None);
        let _ = url.set_username(REDACTED_IN_URL);
        changed = true;
    }
    if let Some(query) = url.query().and_then(|q| redact_params(q, nesting)) {
        url.set_query(Some(&query));
        changed = true;
    }
    if let Some(fragment) = url.fragment().and_then(|f| redact_params(f, nesting)) {
        url.set_fragment(Some(&fragment));
        changed = true;
    }
    if !changed {
        return None;
    }
    if !relative || url.host_str() != Some("relative.invalid") {
        return Some(url.into());
    }
    let path = &url[url::Position::BeforePath..];
    Some(if piece.starts_with('/') {
        path.to_owned()
    } else {
        path.trim_start_matches('/').to_owned()
    })
}

/// `query` with the values of its secret parameters replaced, or `None` when
/// it has none. The other parameters stay as they are written.
fn redact_params(query: &str, nesting: usize) -> Option<String> {
    let mut changed = false;
    let pairs: Vec<String> = query
        .split('&')
        .map(|pair| {
            let Some((name, value)) = url::form_urlencoded::parse(pair.as_bytes()).next() else {
                return pair.to_owned();
            };
            if value.is_empty() {
                return pair.to_owned();
            }
            // A URL copied from HTML separates its parameters with `&amp;`.
            let plain_name = name.rsplit([';', '?']).next().unwrap_or(&name);
            let new = if is_secret_param(plain_name) {
                REDACTED_IN_URL.to_owned()
            } else {
                let new = redact_text_at(&value, nesting + 1);
                if new == value {
                    return pair.to_owned();
                }
                new
            };
            changed = true;
            url::form_urlencoded::Serializer::new(String::new())
                .append_pair(&name, &new)
                .finish()
        })
        .collect();
    changed.then(|| pairs.join("&"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn signed(prefix: &str, claims: Value) -> String {
        let claims = URL_SAFE_NO_PAD.encode(claims.to_string());
        format!("{prefix}.{claims}.c2lnbmF0dXJl")
    }

    #[test]
    fn a_shard_ticket_is_removed_wherever_it_is() {
        let ticket = signed("v1", json!({ "shard": "arena", "sid": "u1", "exp": 1 }));
        let out = redact_value(json!({
            "shard": "arena",
            "ticket": ticket,
            "join": [ticket, format!("use {ticket}.")],
            "ws": format!("wss://app.example/shards/arena?ticket={ticket}&v=2"),
            "path": format!("https://app.example/join/{ticket}"),
        }));
        assert!(!out.to_string().contains("c2lnbmF0dXJl"), "{out}");
        assert_eq!(out["shard"], "arena");
        assert_eq!(out["join"][1], "use [redacted]");
        assert_eq!(
            out["ws"],
            "wss://app.example/shards/arena?ticket=redacted&v=2"
        );
        assert_eq!(redact_value(json!(ticket)), "[redacted]");
    }

    #[test]
    fn signed_urls_lose_their_signature_and_keep_the_rest() {
        for (url, want) in [
            (
                "/api/files/f_1?sig=abc123&exp=99",
                "/api/files/f_1?sig=redacted&exp=99",
            ),
            (
                "https://b.s3.amazonaws.com/a%20b.png?X-Amz-Credential=AK%2Fus&X-Amz-Expires=60&X-Amz-Signature=abc123",
                "https://b.s3.amazonaws.com/a%20b.png?X-Amz-Credential=redacted&X-Amz-Expires=60&X-Amz-Signature=redacted",
            ),
            (
                "https://app.example/cb#access_token=abc123&state=x",
                "https://app.example/cb#access_token=redacted&state=x",
            ),
            (
                "postgres://owner:abc123@db.example/app",
                "postgres://redacted@db.example/app",
            ),
            (
                "See <a href=\"/f?name=a(1).png&amp;sig=abc123\">it</a>",
                "See <a href=\"/f?name=a(1).png&amp%3Bsig=redacted\">it</a>",
            ),
        ] {
            assert_eq!(redact_text(url), want);
        }
        let nested = "https://a.example/go?next=https%3A%2F%2Fb.example%2F%3Fsig%3Dabc123";
        assert!(!redact_text(nested).contains("abc123"));
        assert!(!redact_text("open ![x](/api/files/f?sig=abc123)").contains("abc123"));
        assert!(!redact_text("a=1&token=abc123").contains("abc123"));
    }

    #[test]
    fn secret_fields_are_removed_at_any_depth() {
        let out = redact_value(json!({
            "accessToken": "abc123",
            "refresh_token": "abc123",
            "client-secret": "abc123",
            "tokens": { "a": ["abc123"] },
            "pin": 4321,
            "deep": [{ "Authorization": "Bearer abc123" }],
            "body": "{\"apiKey\":\"abc123\",\"ok\":true}",
        }));
        let text = out.to_string();
        assert!(!text.contains("abc123") && !text.contains("4321"), "{text}");
        assert_eq!(out["body"], r#"{"apiKey":"[redacted]","ok":true}"#);
    }

    #[test]
    fn ordinary_values_stay() {
        let value = json!({
            "id": "abc",
            "url": "https://app.example/a?page=2&q=x#top",
            "max_tokens": 100,
            "token": null,
            "email": "a@b.example",
            "version": "v1.2.3",
            "host": "www.example.com",
            "text": "Is 1 = 1? Yes & no; see #4.",
            "code": "PAID",
            "key": "row-1",
            "json": "{ \"a\": 1 }",
        });
        assert_eq!(redact_value(value.clone()), value);
    }

    #[test]
    fn api_keys_are_removed() {
        let key = "pk.key_abcdefghijklmnopqrstuvwxyz012345.secretsecretsecret";
        let out = redact_value(json!({
            "key": key,
            "id": "key_abc",
            "nested": [{ "token": format!("Bearer {key}") }, "plain"],
        }));
        assert_eq!(out["key"], REDACTED_API_KEY);
        assert_eq!(out["nested"][0]["token"], REDACTED_API_KEY);
        assert_eq!(out["id"], "key_abc");
        assert_eq!(out["nested"][1], "plain");
    }
}
