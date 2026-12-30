//! Studio shell HTML, operator access/elevation helpers, and one-time Studio launch tickets.

use crate::http_transport::{Header, Response};
use crate::Runtime;

/// The frame of the Studio pages that the server renders itself: sign in, no
/// operators, and access denied. The server refuses to serve the Studio
/// bundle on these pages, so they are plain HTML with no script.
///
/// The colors are the ones the Studio bundle uses
/// (`crates/studio_api/web/src/index.css`). `light-dark()` follows the system
/// color scheme.
pub(super) const STUDIO_PAGE_HTML: &str = r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="color-scheme" content="light dark">
<title>__TITLE__</title>
<style>
  :root {
    color-scheme: light dark;
    --bg: light-dark(oklch(0.981 0.001 270), oklch(0.13 0.003 270));
    --panel: light-dark(oklch(1 0 0), oklch(0.155 0.003 270));
    --fg: light-dark(oklch(0.21 0.006 270), oklch(0.93 0.003 270));
    --muted: light-dark(oklch(0.5 0.008 270), oklch(0.66 0.008 270));
    --border: light-dark(oklch(0.916 0.002 270), oklch(0.26 0.005 270));
    --input: light-dark(oklch(0.86 0.003 270), oklch(0.33 0.006 270));
    --code: light-dark(oklch(0.966 0.001 270), oklch(0.205 0.004 270));
    --primary: light-dark(oklch(0.52 0.19 257), oklch(0.66 0.17 255));
    --primary-fg: light-dark(oklch(0.99 0 0), oklch(0.16 0.02 255));
    --err: light-dark(oklch(0.53 0.2 27), oklch(0.72 0.17 22));
  }
  * { box-sizing: border-box; }
  body { margin: 0; min-height: 100vh; display: grid; place-items: center; padding: 24px 16px; background: var(--bg); color: var(--fg); font: 13px/1.45 ui-sans-serif, system-ui, -apple-system, "Segoe UI", Roboto, sans-serif; -webkit-font-smoothing: antialiased; }
  main { width: 100%; max-width: 360px; }
  .brand { display: flex; align-items: center; gap: 8px; margin-bottom: 16px; font-weight: 600; }
  .mark { display: grid; place-items: center; width: 20px; height: 20px; border-radius: 4px; background: var(--primary); color: var(--primary-fg); }
  .card { padding: 20px; background: var(--panel); border: 1px solid var(--border); border-radius: 8px; }
  h1 { margin: 0 0 4px; font-size: 15px; font-weight: 600; }
  p { margin: 0 0 12px; color: var(--muted); }
  ol { margin: 0 0 12px; padding-left: 18px; color: var(--muted); }
  li { margin-bottom: 8px; }
  label { display: block; margin: 12px 0 4px; font-size: 12px; font-weight: 500; }
  input { width: 100%; height: 32px; padding: 0 8px; font: inherit; color: inherit; background: var(--panel); border: 1px solid var(--input); border-radius: 6px; }
  input:focus-visible, button:focus-visible, a:focus-visible { outline: 2px solid var(--primary); outline-offset: 1px; }
  button, a.btn { display: block; width: 100%; height: 32px; margin-top: 16px; padding: 0 12px; font: inherit; font-weight: 500; line-height: 32px; text-align: center; text-decoration: none; color: var(--primary-fg); background: var(--primary); border: 0; border-radius: 6px; cursor: default; }
  button:hover, a.btn:hover { filter: brightness(1.08); }
  pre { margin: 6px 0 0; padding: 8px 10px; background: var(--code); border: 1px solid var(--border); border-radius: 6px; overflow-x: auto; color: var(--fg); }
  code { font-family: ui-monospace, "SF Mono", Menlo, Consolas, monospace; font-size: 12px; }
  .hint { margin: 16px 0 0; padding-top: 12px; border-top: 1px solid var(--border); font-size: 12px; color: var(--muted); }
  @media (max-width: 767px) { input { height: 36px; font-size: 16px; } button, a.btn { height: 36px; line-height: 36px; } }
  .err { margin: 12px 0 0; padding: 8px 10px; border: 1px solid color-mix(in oklab, var(--err) 45%, transparent); background: color-mix(in oklab, var(--err) 10%, transparent); border-radius: 6px; color: var(--err); }
</style>
</head>
<body>
<main>
<div class="brand"><span class="mark" aria-hidden="true"><svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.5" stroke-linecap="round" stroke-linejoin="round"><path d="M13 2 4 14h7l-1 8 9-12h-7z"/></svg></span>Pylon Studio</div>
__BODY__
</main>
</body>
</html>"##;

/// Fill [`STUDIO_PAGE_HTML`]. `title` and `body` are trusted HTML: the caller
/// escapes any value that comes from a request.
pub(super) fn studio_page_html(title: &str, body: &str) -> String {
    // The body goes in last, so text inside it is never read as a placeholder.
    STUDIO_PAGE_HTML
        .replace("__TITLE__", title)
        .replace("__BODY__", body)
}

/// The operator sign-in form.
///
/// The field is the operator's own password. A leaked form gives up one
/// credential that can be revoked, not the superuser secret of the deployment.
///
/// `any_operators` changes the page for a Pylon that has no operator: there is
/// nothing to sign in as, and a browser cannot create an operator. Creating
/// the first operator takes local access or the admin token, so the page
/// shows the command to run.
pub(super) fn studio_login_html(error: Option<&str>, any_operators: bool) -> String {
    let err_html = error
        .map(|e| format!(r#"<div class="err" role="alert">{}</div>"#, html_escape(e)))
        .unwrap_or_default();
    let body = if any_operators {
        r##"<form class="card" method="POST" action="/studio/login" autocomplete="off">
  <h1>Sign in</h1>
  <p>Use your Studio operator account.</p>
  __ERR__
  <label for="username">Username</label>
  <input id="username" name="username" type="text" autocomplete="username" autofocus required>
  <label for="password">Password</label>
  <input id="password" name="password" type="password" autocomplete="current-password" required>
  <button type="submit">Sign in</button>
  <p class="hint">To reset a password, run <code>pylon admin passwd &lt;username&gt;</code> in the project directory.</p>
</form>"##
    } else {
        r##"<div class="card">
  <h1>No operators yet</h1>
  <p>Studio needs an operator account. This Pylon has none.</p>
  __ERR__
  <ol>
    <li>Run this command on the machine that runs Pylon:
      <pre><code>pylon admin create &lt;username&gt;</code></pre>
    </li>
    <li>Reload this page and sign in.</li>
  </ol>
  <p class="hint">If Pylon does not run at <code>http://127.0.0.1:4321</code>, add <code>--url &lt;url&gt;</code> to the command. If Pylon runs with <code>PYLON_ADMIN_TOKEN</code>, set the same variable for the command. If the admins of the app are app users, set <code>PYLON_ADMIN_EMAILS</code> or <code>auth.user.adminField</code> and sign in through the app.</p>
</div>"##
    };
    studio_page_html(
        "Pylon Studio &middot; sign in",
        &body.replace("__ERR__", &err_html),
    )
}

/// HTML-escape for values interpolated into the pages above.
pub(super) fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// Does this URL want the Studio shell HTML?
///
/// Studio routes client-side but writes real URLs (`/studio/health`,
/// `/studio/e/User`), so every path under `/studio/` that isn't one of the
/// framework's own endpoints has to return the shell — otherwise a refresh or
/// a pasted deep link 404s, which is exactly what the URL scheme was added to
/// fix.
///
/// Endpoints carved out here serve their own thing and must not be shadowed:
/// `logout` redirects, `extensions.js` is JavaScript. They're matched exactly,
/// because a `starts_with` would also swallow a page id that merely begins
/// with the same letters.
///
/// Note the deliberate absence of a `starts_with("/studio")` anywhere: that
/// exact bug once made the runtime swallow app routes like `/studios` and
/// `/studio-tour`. The prefix must be `/studio/` with the slash, or the whole
/// string `/studio`.
/// Header the Studio page sets on its API calls, so the server knows the
/// call is Studio's and may use the operator session.
pub(crate) const STUDIO_HEADER: &str = "x-pylon-studio";

/// Cookie that carries a Studio operator's session. Separate from the app's
/// session cookie, so signing in to Studio does not sign anyone in to the
/// app, and signing out of the app does not end the Studio session.
pub(crate) fn studio_cookie_name(cookie: &pylon_auth::CookieConfig) -> String {
    format!("{}_studio", cookie.name)
}

/// Whether a request is Studio's: a Studio page or endpoint (`/studio`,
/// `/studio/...`), the admin API (`/admin/...`, `/api/admin/...`), or an API
/// call carrying [`STUDIO_HEADER`]. Only these may act as an operator.
pub(crate) fn is_studio_request(url: &str, has_studio_header: bool) -> bool {
    let path = url.split('?').next().unwrap_or(url);
    has_studio_header
        || path == "/studio"
        || path.starts_with("/studio/")
        || path.starts_with("/admin/")
        || path.starts_with("/api/admin/")
}

/// Make an operator session anonymous. Operators own no row in the app's
/// User entity; on the app's routes their session must not act as a user.
pub(crate) fn drop_operator_identity(
    accounts: &pylon_auth::AccountStore,
    auth_ctx: &mut pylon_auth::AuthContext,
) {
    if auth_ctx.is_api_key_auth() {
        return;
    }
    let Some(uid) = auth_ctx.user_id.as_deref() else {
        return;
    };
    // The prefix check keeps app users off the store lookup; the lookup keeps
    // an app whose own ids start with `op_` from losing its users.
    if pylon_auth::operator::is_operator_user_id(uid)
        && pylon_auth::operator::find_by_user_id(accounts, uid).is_some()
    {
        *auth_ctx = pylon_auth::AuthContext::anonymous();
    }
}

/// Response header set when the request's bearer token resolved to no one:
/// an unknown, expired or revoked session token, or an operator session on
/// an app route. A client that stored the token clears it on this header.
pub(crate) const BEARER_REJECTED_HEADER: &str = "X-Pylon-Bearer-Rejected";

pub(super) fn is_studio_shell_path(url: &str) -> bool {
    let path = url.split('?').next().unwrap_or(url);
    if path == "/studio" || path == "/studio/" {
        return true;
    }
    let Some(rest) = path.strip_prefix("/studio/") else {
        return false;
    };
    !matches!(
        rest.trim_end_matches('/'),
        "login" | "logout" | "extensions.js"
    ) && !rest.starts_with("modules/")
}

#[cfg(test)]
mod studio_shell_path_tests {
    use super::is_studio_shell_path;

    #[test]
    fn serves_the_shell_for_client_routes() {
        for p in [
            "/studio",
            "/studio/",
            "/studio/overview",
            "/studio/health",
            "/studio/e/User",
            "/studio/e/User/",
            "/studio/custom-extension-page",
            "/studio/health?tab=1",
        ] {
            assert!(is_studio_shell_path(p), "{p} should render the shell");
        }
    }

    #[test]
    fn does_not_shadow_the_frameworks_own_studio_endpoints() {
        for p in [
            "/studio/login",
            "/studio/logout",
            "/studio/extensions.js",
            "/studio/modules/react.js",
        ] {
            assert!(!is_studio_shell_path(p), "{p} must keep its own handler");
        }
    }

    #[test]
    fn does_not_swallow_app_routes_that_merely_start_with_studio() {
        // The prefix trap this file has hit before: a bare
        // `starts_with("/studio")` 404'd legitimate app pages.
        for p in ["/studios", "/studio-tour", "/studiox/y", "/", "/api/studio"] {
            assert!(!is_studio_shell_path(p), "{p} belongs to the app");
        }
    }

    #[test]
    fn only_the_shared_modules_may_be_cached() {
        for p in [
            "/studio",
            "/studio/",
            "/studio?tab=1",
            "/studio/e/User",
            "/studio/extensions.js?v=2",
        ] {
            assert!(super::is_private_studio_path(p), "{p}");
        }
        for p in ["/studio/modules/react.js", "/studios", "/"] {
            assert!(!super::is_private_studio_path(p), "{p}");
        }
    }

    #[test]
    fn a_page_id_beginning_like_a_reserved_endpoint_still_routes() {
        // `logout-history` starts with "logout"; exact matching is what keeps
        // it a page rather than a redirect.
        for p in ["/studio/logout-history", "/studio/extensions.json"] {
            assert!(is_studio_shell_path(p), "{p} should render the shell");
        }
    }
}

/// Who may load Studio.
///
/// Studio renders live rows, the whole schema, and operational controls, so it
/// requires a *person*: a signed-in user that this app's own admin designation
/// — `auth.user.adminField` or `PYLON_ADMIN_EMAILS`, both applied by
/// [`lift_admin`] — considers an admin.
///
/// Deliberately NOT sufficient:
///
/// - **`PYLON_ADMIN_TOKEN`.** A shared secret is not an identity. It has no
///   user row, no email, and nothing to attribute a destructive row edit to,
///   and reaching Studio with it meant pasting the production superuser secret
///   into a browser form that parked it in `localStorage`, readable by any XSS
///   on the origin. The token stays valid for the machine-facing `/admin/*`
///   endpoints, whose callers are deploy scripts with no session to speak of.
///   [`pylon_auth::AuthContext::admin`] fabricates the user id `__admin__`,
///   which owns no row in the User entity — that is what the row check rejects.
/// - **Guests.** A guest id exists so a cart can outlive a page load, not to
///   identify anyone.
/// - **API keys.** A `pk.*` token carries the scope its issuer chose;
///   `lift_admin` already refuses to promote one, and Studio is not a scope.
/// - **Dev mode.** The previous gate skipped every check whenever
///   `PYLON_DEV_MODE` was set, so `pylon dev` served the entire data model —
///   every entity, field, function and policy name — to any unauthenticated
///   caller that could reach the port. A LAN peer, an ngrok tunnel and a
///   forwarded Codespace port all qualify.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StudioAccess {
    /// Signed-in admin user. Serve Studio.
    Granted,
    /// A real user, but not an admin of this app. Say so rather than bouncing
    /// them back through a login they already passed.
    NotAdmin,
    /// No usable identity. Send them to the app's login page.
    Anonymous,
}

/// Resolve [`StudioAccess`] for a request whose `auth_ctx` has already been
/// through [`lift_admin`].
// ---------------------------------------------------------------------------
// Studio access tickets — one-command owner sign-in (`pylon studio`)
//
// The operator never sees the app's admin token. The control plane (which
// holds PYLON_STUDIO_TOKEN) POSTs /admin/studio-ticket to mint a single-use,
// short-lived ticket; the browser then GETs /studio/enter?ticket=<t>, which
// consumes it and mints an operator session. The ticket is bound to a
// reserved `cloud-owner` operator, so the existing studio_access() operator
// grant applies unchanged — no new grant path in the security-critical gate.
// ---------------------------------------------------------------------------

/// Username of the reserved operator that studio tickets sign in as. It is
/// created on first ticket mint. Its password is random and never surfaced,
/// so it is a ticket-only identity, not a standing password login.
pub(super) const STUDIO_TICKET_OPERATOR: &str = "cloud-owner";

/// A minted ticket's lifetime. The control plane mints it and opens the
/// browser at once, so two minutes is ample and keeps the window tight.
pub(super) const STUDIO_TICKET_TTL_SECS: u64 = 120;

pub(super) fn studio_epoch_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[allow(clippy::type_complexity)]
pub(super) fn studio_ticket_store(
) -> &'static std::sync::Mutex<std::collections::HashMap<String, (String, u64)>> {
    static STORE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, (String, u64)>>,
    > = std::sync::OnceLock::new();
    STORE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// Mint a single-use studio ticket bound to `operator_user_id`. Returns the
/// opaque ticket string (64 hex chars from the platform CSPRNG).
pub(super) fn mint_studio_ticket(operator_user_id: &str) -> String {
    use rand::RngCore as _;
    let mut raw = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut raw);
    let ticket: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    let now = studio_epoch_secs();
    let mut store = studio_ticket_store().lock().unwrap();
    // Prune expired entries so unclaimed tickets can't grow the map unbounded.
    store.retain(|_, (_, exp)| *exp > now);
    store.insert(
        ticket.clone(),
        (operator_user_id.to_string(), now + STUDIO_TICKET_TTL_SECS),
    );
    ticket
}

/// Consume a studio ticket. Returns the bound operator user id when the ticket
/// is present and unexpired, and removes it so it works only once.
pub(super) fn consume_studio_ticket(ticket: &str) -> Option<String> {
    if ticket.is_empty() {
        return None;
    }
    let mut store = studio_ticket_store().lock().unwrap();
    let (user_id, expiry) = store.remove(ticket)?;
    if expiry <= studio_epoch_secs() {
        return None;
    }
    Some(user_id)
}

/// Find or create the reserved studio-ticket operator, returning its user id.
pub(super) fn ensure_studio_ticket_operator(accounts: &pylon_auth::AccountStore) -> Option<String> {
    let find = || {
        pylon_auth::operator::list(accounts)
            .into_iter()
            .find(|o| o.username == STUDIO_TICKET_OPERATOR)
            .map(|o| o.user_id)
    };
    if let Some(uid) = find() {
        return Some(uid);
    }
    // First mint: create it with a random, never-returned password. On a lost
    // race with a concurrent mint, `create` errors and we look it up instead.
    use rand::RngCore as _;
    let mut raw = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut raw);
    let pw: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    match pylon_auth::operator::create(accounts, STUDIO_TICKET_OPERATOR, &pw) {
        Ok(op) => Some(op.user_id),
        Err(_) => find(),
    }
}

#[cfg(test)]
mod studio_ticket_tests {
    use super::*;

    #[test]
    fn ticket_is_single_use() {
        let uid = "op_single_use".to_string();
        let t = mint_studio_ticket(&uid);
        assert_eq!(consume_studio_ticket(&t), Some(uid)); // first use signs in
        assert_eq!(consume_studio_ticket(&t), None); // reuse is rejected
    }

    #[test]
    fn ticket_rejects_empty_unknown_and_expired() {
        assert_eq!(consume_studio_ticket(""), None);
        assert_eq!(consume_studio_ticket("not-a-real-ticket"), None);
        // An already-expired entry is rejected, not signed in.
        studio_ticket_store()
            .lock()
            .unwrap()
            .insert("stale".into(), ("op_x".into(), 1));
        assert_eq!(consume_studio_ticket("stale"), None);
    }
}

pub(crate) fn studio_access(
    runtime: &Runtime,
    accounts: &pylon_auth::AccountStore,
    auth_ctx: &pylon_auth::AuthContext,
) -> StudioAccess {
    // `is_authenticated()` is already "real user id AND not a guest".
    let authenticated = auth_ctx.is_authenticated();
    let uid = auth_ctx.user_id.clone().unwrap_or_default();
    let is_operator =
        authenticated && pylon_auth::operator::find_by_user_id(accounts, &uid).is_some();
    let user_row_exists = authenticated
        && !is_operator
        && runtime
            .get_by_id(runtime.manifest().auth.user.entity.as_str(), &uid)
            .ok()
            .flatten()
            .is_some();
    studio_access_for(
        auth_ctx.is_api_key_auth(),
        authenticated,
        user_row_exists,
        is_operator,
        auth_ctx.is_admin,
    )
}

/// Pure core of [`studio_access`]. Split out from the store lookups so the
/// table below can drive every combination without standing up a Runtime.
///
/// An operator needs no `is_admin` check: being an operator is the grant.
/// [`lift_operator`] sets `is_admin` on the context for the API calls Studio
/// then makes, but this gate must not depend on that having run — a Studio
/// that opens only because a second, separate function did its job is one
/// refactor away from opening when it didn't.
pub(super) fn studio_access_for(
    is_api_key: bool,
    is_authenticated: bool,
    user_row_exists: bool,
    is_operator: bool,
    is_admin: bool,
) -> StudioAccess {
    if is_api_key || !is_authenticated {
        return StudioAccess::Anonymous;
    }
    if is_operator {
        return StudioAccess::Granted;
    }
    if !user_row_exists {
        return StudioAccess::Anonymous;
    }
    if is_admin {
        StudioAccess::Granted
    } else {
        StudioAccess::NotAdmin
    }
}

/// Lift `is_admin` for a Studio operator's session.
///
/// Runs alongside [`lift_admin`], which can't do this job: it resolves the
/// app's User entity, and an operator deliberately owns no row there. Without
/// it an operator would pass the Studio gate and then watch every panel fail —
/// `/api/entities/*` is policy-gated and `/admin/*` needs admin, so a Studio
/// that loads but reads nothing is not access.
///
/// Scoped to the API dispatcher on purpose. SSR auth
/// (`frontend::resolve_request_auth`) does not lift operators, so ops staff
/// don't silently become admins of the app's own pages. An operator credential
/// exists to run the deployment, not to browse the product as a superuser.
pub(crate) fn lift_operator(
    accounts: &pylon_auth::AccountStore,
    auth_ctx: &mut pylon_auth::AuthContext,
) {
    if auth_ctx.is_admin || auth_ctx.is_api_key_auth() || !auth_ctx.is_authenticated() {
        return;
    }
    let Some(uid) = auth_ctx.user_id.clone() else {
        return;
    };
    // Cheap prefix check first: almost every session is an app user, and none
    // of them should pay a store lookup for a branch that cannot apply.
    if !pylon_auth::operator::is_operator_user_id(&uid) {
        return;
    }
    if pylon_auth::operator::find_by_user_id(accounts, &uid).is_some() {
        auth_ctx.is_admin = true;
        if !auth_ctx.roles.iter().any(|r| r == "admin") {
            auth_ctx.roles.push("admin".into());
        }
    }
}

#[cfg(test)]
mod studio_access_tests {
    use super::{studio_access_for, StudioAccess};

    /// Named args — a bare `studio_access_for(false, true, true, true)` at each
    /// call site is unreadable and easy to transpose.
    fn access(
        is_api_key: bool,
        is_authenticated: bool,
        user_row_exists: bool,
        is_admin: bool,
    ) -> StudioAccess {
        studio_access_for(
            is_api_key,
            is_authenticated,
            user_row_exists,
            /* is_operator */ false,
            is_admin,
        )
    }

    /// Same, for a session that resolved to a Studio operator.
    fn operator_access(is_api_key: bool, is_authenticated: bool) -> StudioAccess {
        studio_access_for(
            is_api_key,
            is_authenticated,
            /* user_row_exists */ false,
            /* is_operator */ true,
            /* is_admin */ false,
        )
    }

    #[test]
    fn signed_in_admin_user_is_the_only_way_in() {
        assert_eq!(access(false, true, true, true), StudioAccess::Granted);
    }

    #[test]
    fn admin_token_alone_never_opens_studio() {
        // `AuthContext::admin()` — what PYLON_ADMIN_TOKEN produces — is
        // authenticated and is_admin, but its `__admin__` user id owns no row
        // in the User entity. Studio is for people; the token keeps working on
        // /admin/* where the caller is a script.
        assert_eq!(
            access(false, true, /* user_row_exists */ false, true),
            StudioAccess::Anonymous
        );
    }

    #[test]
    fn anonymous_is_refused() {
        assert_eq!(access(false, false, false, false), StudioAccess::Anonymous);
    }

    #[test]
    fn guest_is_refused() {
        // `is_authenticated()` is already false for a guest, so a guest looks
        // identical to anonymous here. Pinned so a future change that starts
        // treating guests as authenticated has to confront this line.
        assert_eq!(access(false, false, true, false), StudioAccess::Anonymous);
    }

    #[test]
    fn api_key_is_refused_even_for_an_admin_user() {
        // A scoped `pk.*` token minted for an admin's account must not inherit
        // Studio. Belt and braces: `lift_admin` also refuses to promote an
        // API-key context, so `is_admin` should already be false — this pins
        // the outcome even if that ever regresses.
        assert_eq!(
            access(/* is_api_key */ true, true, true, true),
            StudioAccess::Anonymous
        );
    }

    #[test]
    fn signed_in_non_admin_is_told_so_not_redirected() {
        // Distinct from Anonymous on purpose: bouncing a signed-in user to a
        // login they already passed is a loop, not a fix.
        assert_eq!(access(false, true, true, false), StudioAccess::NotAdmin);
    }

    #[test]
    fn an_operator_gets_in_without_an_app_user_row() {
        // The whole point of operators: a Pylon with no users at all — an
        // API-only backend, a brand-new project — still has a way in.
        assert_eq!(
            operator_access(/* is_api_key */ false, /* is_authenticated */ true),
            StudioAccess::Granted
        );
    }

    #[test]
    fn an_operator_grant_does_not_depend_on_is_admin_having_been_lifted() {
        // `lift_operator` sets is_admin for the API calls Studio makes, but the
        // gate resolves the operator itself. If this ever starts requiring
        // is_admin, an ordering change elsewhere silently locks operators out.
        assert_eq!(
            studio_access_for(false, true, false, true, /* is_admin */ false),
            StudioAccess::Granted
        );
    }

    #[test]
    fn an_operator_presenting_an_api_key_is_still_refused() {
        // Operators are a login, not a scope. A `pk.*` token must not inherit
        // Studio just because it resolved to an operator's id.
        assert_eq!(
            operator_access(/* is_api_key */ true, true),
            StudioAccess::Anonymous
        );
    }

    #[test]
    fn a_deleted_operator_loses_access_even_with_a_live_session() {
        // `pylon admin rm` deletes the credential; the cookie can outlive it.
        // Once the operator no longer resolves, `is_operator` is false and
        // there's no app User row to fall back on.
        assert_eq!(
            studio_access_for(false, true, false, /* is_operator */ false, false),
            StudioAccess::Anonymous
        );
    }

    #[test]
    fn a_session_whose_user_row_was_deleted_is_refused() {
        // Deleting the User row is how an operator revokes a person. The
        // session cookie can outlive it; access must not.
        assert_eq!(
            access(false, true, /* user_row_exists */ false, true),
            StudioAccess::Anonymous
        );
    }
}

/// The page for a signed-in user who is not an admin. The session works, so
/// the server does not send the user back to the sign-in page. The page says
/// what is wrong and links to sign out.
pub(super) fn studio_no_access_html() -> String {
    studio_page_html(
        "Pylon Studio &middot; access denied",
        r##"<div class="card">
  <h1>Studio access denied</h1>
  <p>Your account is signed in, but it is not an admin of this Pylon.</p>
  <form method="POST" action="/studio/logout"><button type="submit">Sign out</button></form>
  <p class="hint">To get access, ask the person who runs this Pylon to make your account an admin.</p>
</div>"##,
    )
}

/// The page at `GET /studio/logout`. Its form ends the session.
pub(super) fn studio_logout_html() -> String {
    studio_page_html(
        "Pylon Studio &middot; sign out",
        r##"<form class="card" method="POST" action="/studio/logout">
  <h1>Sign out of Studio</h1>
  <button type="submit">Sign out</button>
</form>"##,
    )
}

/// Security headers for a Studio reply, and `no-store`: the page names every
/// entity, field and function of the app, so no cache may keep it.
pub(super) fn studio_response<R: std::io::Read>(response: Response<R>) -> Response<R> {
    crate::server::with_security_headers(response)
        .with_header(Header::from_bytes("Cache-Control", "no-store").unwrap())
}

/// Every Studio path except `/studio/modules/`, whose files are the same for
/// every app and hold no data.
pub(super) fn is_private_studio_path(url: &str) -> bool {
    let path = url.split('?').next().unwrap_or(url);
    path == "/studio"
        || path
            .strip_prefix("/studio/")
            .is_some_and(|rest| !rest.starts_with("modules/"))
}

/// Tiny URL-decoder for form-encoded field values.
/// Handles `%xx` escapes; `+` → space conversion happens at the
/// caller. Doesn't allocate when there's nothing to decode.
pub(super) fn percent_decode_str(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex_digit(bytes[i + 1]), hex_digit(bytes[i + 2])) {
                out.push((h << 4) | l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(super) fn hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
