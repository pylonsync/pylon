//! `/api/auth/invites/:token/accept`: the link in an invite email, and the
//! API that accepts an invite by its token.
//!
//! A link must not change anything when it is opened: mail scanners and link
//! previews open links, and another site can make a browser open one. So GET
//! shows the organization, the role and the account, with one button. The
//! button sends the POST that accepts. A browser form gets a redirect as its
//! answer, every other caller of POST gets JSON.

use super::auth::{accept_error_status, audit_invite_accept, auth_link_base, refuse_delegated};
use crate::{json_error, url_encode, RouterContext};
use pylon_auth::org::{AcceptError, Invite, Org};
use pylon_http::HttpMethod;

type Response = (u16, String);

pub(super) fn handle(ctx: &RouterContext, method: HttpMethod, url: &str) -> Option<Response> {
    let token = url
        .strip_prefix("/api/auth/invites/")?
        .split('?')
        .next()?
        .strip_suffix("/accept")?;
    if let Some(refused) = refuse_delegated(ctx, "Accepting an invite requires a session") {
        return Some(refused);
    }
    match method {
        HttpMethod::Get => Some(show(ctx, token)),
        HttpMethod::Post if is_form(ctx) => Some(accept_form(ctx, token)),
        HttpMethod::Post => Some(accept(ctx, token)),
        _ => None,
    }
}

/// Every outcome other than the page is a redirect, because a person opened
/// the link: to sign in first, to the app when the invite was used, or to the
/// login page with the reason in `invite_error`.
fn show(ctx: &RouterContext, token: &str) -> Response {
    let (user_id, email) = match account(ctx) {
        Ok(account) => account,
        Err(why) => return not_signed_in(ctx, token, why),
    };
    match ctx.orgs.preview_invite(token, &user_id, &email) {
        Ok((org, invite)) => {
            ctx.set_response_content_type("text/html; charset=utf-8");
            ctx.add_response_header("Cache-Control", "no-store");
            ctx.add_response_header(
                "Content-Security-Policy",
                "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; frame-ancestors 'none'",
            );
            // The address of the page holds the token. The form still sends
            // its Origin.
            ctx.add_response_header("Referrer-Policy", "same-origin");
            (200, page(&org, &invite, &email))
        }
        Err(e) => refused(ctx, &e),
    }
}

fn accept_form(ctx: &RouterContext, token: &str) -> Response {
    let (user_id, email) = match account(ctx) {
        Ok(account) => account,
        Err(why) => return not_signed_in(ctx, token, why),
    };
    match ctx.orgs.accept_invite(token, &user_id, &email) {
        Ok(membership) => {
            audit_invite_accept(ctx, &user_id, &membership.org_id, "invite_link");
            redirect(ctx, "/?invite=accepted")
        }
        Err(e) => refused(ctx, &e),
    }
}

fn accept(ctx: &RouterContext, token: &str) -> Response {
    let (user_id, email) = match account(ctx) {
        Ok(account) => account,
        Err("NO_EMAIL") => return (400, json_error("NO_EMAIL", "Account has no email")),
        Err(code) => return (401, json_error(code, "Login required to accept an invite")),
    };
    match ctx.orgs.accept_invite(token, &user_id, &email) {
        Ok(membership) => {
            audit_invite_accept(ctx, &user_id, &membership.org_id, "invite_token");
            let body = serde_json::json!({
                "org_id": membership.org_id,
                "role": membership.role.as_str(),
            });
            (200, body.to_string())
        }
        Err(e) => (
            accept_error_status(&e),
            json_error(e.code(), &e.to_string()),
        ),
    }
}

/// The caller's id and email address, or the code of what is missing.
fn account(ctx: &RouterContext) -> Result<(String, String), &'static str> {
    let user_id = ctx.auth_ctx.user_id.clone().ok_or("AUTH_REQUIRED")?;
    let row = ctx
        .store
        .get_by_id(&ctx.store.manifest().auth.user.entity, &user_id)
        .ok()
        .flatten()
        .ok_or("AUTH_REQUIRED")?;
    let email = row.get("email").and_then(|v| v.as_str());
    Ok((user_id, email.ok_or("NO_EMAIL")?.to_string()))
}

fn is_form(ctx: &RouterContext) -> bool {
    ctx.request_headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("content-type")
            && value
                .trim_start()
                .to_ascii_lowercase()
                .starts_with("application/x-www-form-urlencoded")
    })
}

fn not_signed_in(ctx: &RouterContext, token: &str, why: &str) -> Response {
    if ctx.auth_ctx.user_id.is_some() {
        return redirect(ctx, &format!("/login?invite_error={why}"));
    }
    let token = url_encode(token);
    redirect(
        ctx,
        &format!("/login?next=/api/auth/invites/{token}/accept"),
    )
}

/// A person who opens a used link again is where they want to be, so a
/// membership that exists counts as accepted.
fn refused(ctx: &RouterContext, e: &AcceptError) -> Response {
    match e {
        AcceptError::AlreadyMember => redirect(ctx, "/?invite=accepted"),
        AcceptError::AlreadyAccepted => redirect(ctx, "/?invite=already_accepted"),
        e => redirect(ctx, &format!("/login?invite_error={}", e.code())),
    }
}

/// 303, so that a browser follows a form's answer with a GET.
fn redirect(ctx: &RouterContext, target: &str) -> Response {
    ctx.add_response_header("Location", format!("{}{target}", auth_link_base(ctx)));
    (303, String::new())
}

fn page(org: &Org, invite: &Invite, email: &str) -> String {
    let org = escape(&org.name);
    let role = escape(invite.role.as_str());
    let email = escape(email);
    format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="robots" content="noindex">
<title>Join {org}</title>
<style>
:root {{ color-scheme: light dark; }}
body {{ margin: 0; min-height: 100vh; min-height: 100dvh; display: grid; place-items: center; font: 16px/1.5 system-ui, sans-serif; background: Canvas; color: CanvasText; }}
main {{ box-sizing: border-box; width: 100%; max-width: 26rem; padding: 1.5rem; overflow-wrap: anywhere; }}
h1 {{ margin: 0 0 1rem; font-size: 1.5rem; line-height: 1.25; font-weight: 600; }}
p {{ margin: 0 0 .5rem; }}
button {{ margin-top: 1rem; width: 100%; min-height: 2.75rem; border: 0; border-radius: .5rem; font: inherit; font-weight: 600; background: CanvasText; color: Canvas; cursor: pointer; }}
button:focus-visible {{ outline: 2px solid CanvasText; outline-offset: 2px; }}
</style>
</head>
<body>
<main>
<h1>Join {org}</h1>
<p>Your role is {role}.</p>
<p>You are signed in as {email}.</p>
<form method="post"><button type="submit">Accept the invite</button></form>
</main>
</body>
</html>
"#
    )
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::escape;

    #[test]
    fn names_are_text_on_the_page() {
        assert_eq!(
            escape(r#"<b a="1">O'Neil & Co</b>"#),
            "&lt;b a=&quot;1&quot;&gt;O&#39;Neil &amp; Co&lt;/b&gt;"
        );
    }
}
