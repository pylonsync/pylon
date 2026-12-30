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
                    (redact_text_at(&name, nesting), value)
                })
                .fold(serde_json::Map::new(), keep_field),
        ),
        other => other,
    }
}

/// Add a field. Two names can be the same after their credentials are
/// removed; the second one gets a number.
fn keep_field(
    mut fields: serde_json::Map<String, Value>,
    (name, value): (String, Value),
) -> serde_json::Map<String, Value> {
    let mut unique = name.clone();
    let mut n = fields.len();
    while fields.contains_key(&unique) {
        n += 1;
        unique = format!("{name} ({n})");
    }
    fields.insert(unique, value);
    fields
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
                .map(|(field, value)| (redact_text(&field), redact_all(name, value)))
                .fold(serde_json::Map::new(), keep_field),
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
    let text = redact_fields(text);
    let text = replace_pieces(
        &text,
        |c| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')),
        |piece| is_signed_token(piece).then(|| REDACTED.into()),
    );
    replace_pieces(
        &text,
        |c| c.is_whitespace() || matches!(c, '"' | '<' | '>' | '`'),
        |piece| redact_url(piece, nesting),
    )
}

/// `text` without the values of its secret fields. For text that no JSON
/// parser accepts: JSON inside a sentence, JSON that was cut off, a JSON
/// string inside another one, or the printed form of an object
/// (`{ token: 'abc' }`). A value without an end goes up to the end of the
/// text. A name without quotes counts only before a quoted value or a list,
/// so `Invalid token: expired` stays.
fn redact_fields(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut at = 0;
    while let Some(colon) = text[at..].find(':').map(|found| at + found) {
        at = colon + 1;
        let Some((name, quoted)) = field_name(&text[copied..colon]) else {
            continue;
        };
        if !is_secret_name(name) {
            continue;
        }
        let start = at + blank_len(&text[at..]);
        if let Some((from, len)) = secret_value(&text[start..], name, quoted) {
            out.push_str(&text[copied..start + from]);
            out.push_str(REDACTED);
            copied = start + from + len;
            at = copied;
        }
    }
    out.push_str(&text[copied..]);
    out
}

/// The field name that `before` ends with, and whether it is in quotes.
fn field_name(before: &str) -> Option<(&str, bool)> {
    let before = before.trim_end();
    let bare = before.trim_end_matches(QUOTES);
    let quoted = bare.len() < before.len();
    let bare = if quoted {
        bare.trim_end_matches('\\')
    } else {
        bare
    };
    let start = bare
        .rfind(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '$')))
        .map_or(0, |at| {
            at + bare[at..].chars().next().map_or(1, char::len_utf8)
        });
    let name = &bare[start..];
    (!name.is_empty()).then_some((name, quoted))
}

const QUOTES: [char; 3] = ['"', '\'', '`'];

/// The length of the white space `text` starts with. An escaped line break
/// (`\n` in a JSON string that holds JSON) counts.
fn blank_len(text: &str) -> usize {
    let mut rest = text;
    loop {
        let next = rest.trim_start();
        let after = next.trim_start_matches('\\');
        if after.len() < next.len() && after.starts_with(['n', 'r', 't']) {
            rest = &after[1..];
        } else {
            return text.len() - next.len();
        }
    }
}

/// Where the value that `text` starts with begins and how long it is, when it
/// can hold the credential of field `name`. Quotes are not part of it.
fn secret_value(text: &str, name: &str, quoted_name: bool) -> Option<(usize, usize)> {
    let escapes = text.len() - text.trim_start_matches('\\').len();
    if let Some(quote) = text[escapes..]
        .chars()
        .next()
        .filter(|c| QUOTES.contains(c))
    {
        let from = escapes + 1;
        let len = string_len(&text[from..], quote, escapes);
        return (len > 0).then_some((from, len));
    }
    if text.starts_with(['{', '[']) {
        return Some((0, group_len(text)));
    }
    if !quoted_name {
        return None;
    }
    let len = text
        .find(|c: char| c.is_whitespace() || matches!(c, ',' | '}' | ']' | '"' | '\\'))
        .unwrap_or(text.len());
    let value = &text[..len];
    let count = normalized(name).ends_with("token") && value.parse::<f64>().is_ok();
    let plain = value.is_empty() || count || matches!(value, "null" | "true" | "false");
    (!plain).then_some((0, len))
}

/// The length of the string `text` starts with, up to its closing `quote`.
/// The opening quote has `escapes` backslashes before it: none in plain JSON,
/// 1 in JSON inside a JSON string, 3 one level deeper. A quote with fewer
/// closes an outer string and ends this one too.
fn string_len(text: &str, quote: char, escapes: usize) -> usize {
    let mut backslashes = 0usize;
    for (at, c) in text.char_indices() {
        if c == '\\' {
            backslashes += 1;
        } else {
            if c == quote && closes(backslashes, escapes) {
                return at - backslashes.min(escapes);
            }
            backslashes = 0;
        }
    }
    text.len()
}

/// Whether a quote after `backslashes` closes a string whose opening quote
/// has `escapes` of them.
fn closes(backslashes: usize, escapes: usize) -> bool {
    if backslashes & 1 == 0 {
        // Escaped backslashes, then a bare quote.
        return true;
    }
    escapes > 0 && closes(backslashes / 2, escapes / 2)
}

/// The length of the list or object `text` starts with, up to the bracket
/// that closes it. Brackets in strings do not count.
fn group_len(text: &str) -> usize {
    let mut depth = 0usize;
    let mut at = 0;
    let mut escapes = 0;
    while let Some(c) = text[at..].chars().next() {
        at += c.len_utf8();
        match c {
            '{' | '[' => depth += 1,
            '}' | ']' => {
                depth -= 1;
                if depth == 0 {
                    return at;
                }
            }
            _ if QUOTES.contains(&c) => {
                at += string_len(&text[at..], c, escapes);
                at += text[at..].len() - text[at..].trim_start_matches('\\').len();
                at = text.len().min(at + 1);
            }
            _ => {}
        }
        escapes = if c == '\\' { escapes + 1 } else { 0 };
    }
    text.len()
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
    fn a_credential_in_a_field_name_is_removed() {
        let first = signed("v1", json!({ "sub": "u1", "exp": 1 }));
        let second = signed("v1", json!({ "sub": "u2", "exp": 1 }));
        let mut sessions = serde_json::Map::new();
        sessions.insert(first.clone(), json!("a"));
        sessions.insert(second.clone(), json!("b"));
        let out = redact_value(json!({ "seen": sessions, "secret": { first: 1 } }));
        assert!(!out.to_string().contains("c2lnbmF0dXJl"), "{out}");
        assert_eq!(out["seen"].as_object().unwrap().len(), 2, "{out}");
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
    fn secret_fields_are_removed_from_text_that_is_not_json() {
        let whole = json!({
            "id": 7,
            "apiKey": "abc123\" \\",
            "nested": { "tokens": ["abc123", { "a]": "abc123" }], "max_tokens": 5 },
            "pin": 4321,
            "end": "kept",
        });
        let compact = whole.to_string();
        let pretty = serde_json::to_string_pretty(&whole).unwrap();
        let twice = json!({ "body": compact }).to_string();
        let thrice = json!({ "body": twice }).to_string();
        for text in [&compact, &pretty, &twice, &thrice] {
            let stored = redact_text(&format!("Request failed: {text} (400)"));
            assert!(!stored.contains("abc123"), "{stored}");
            assert!(!stored.contains("4321"), "{stored}");
            assert!(
                stored.contains("kept") && stored.ends_with("(400)"),
                "{stored}"
            );
            // Cut anywhere, also inside a name, an escape or a value.
            for end in (0..text.len()).filter(|end| text.is_char_boundary(*end)) {
                let stored = redact_text(&text[..end]);
                assert!(!stored.contains("abc"), "{} -> {stored}", &text[..end]);
                assert!(!stored.contains("43"), "{} -> {stored}", &text[..end]);
            }
        }
        for (text, want) in [
            (
                "bad config { token: 'abc123', port: 80 }",
                "bad config { token: '[redacted]', port: 80 }",
            ),
            ("password: \"abc123\"", "password: \"[redacted]\""),
            ("secrets: [ 'abc123' ] end", "secrets: [redacted] end"),
        ] {
            assert_eq!(redact_text(text), want);
        }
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
        for text in [
            "Invalid token: expired",
            "It can't: the \"id\": \"7\" is taken",
            "{\"max_tokens\": 100, \"token\": null, \"id\"",
            "Unexpected token '}': see line 3",
        ] {
            assert_eq!(redact_text(text), text);
        }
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
