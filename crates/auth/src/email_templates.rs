//! Email template customization with safe variable substitution.
//!
//! Pylon's auth flows send 8 transactional emails: magic code,
//! magic link, password reset, email change code, email change
//! confirmation, email change notice, org invite, and email verification. Apps that want branded copy
//! override the subject + body via env vars
//! (`PYLON_EMAIL_TEMPLATE_<KIND>_{SUBJECT,BODY}`). Every template may
//! use `{{app_name}}`, from `PYLON_EMAIL_APP_NAME`; the defaults do not
//! name the framework.
//!
//! One Pylon app can be the account service of several products. An
//! email brand gives such a product its own name in the sign-up mail:
//! `PYLON_EMAIL_BRAND_<KEY>_APP_NAME=Acme` defines the brand `<key>`, and
//! a request that names it (`emailBrand` in the body) gets `Acme` as
//! `{{app_name}}` and as the sender's display name. The request picks
//! among the brands the operator defined; it never supplies a name.
//!
//! **Security posture:**
//! - `{{var}}` substitution ONLY for the per-template allowlisted
//!   variable names. Anything else in the template is literal —
//!   no `{{ env.SECRET }}` or `{{ exec("rm -rf /") }}` injection
//!   vectors, no Tera/Handlebars surface.
//! - Templates come from env vars set by the operator (not user
//!   input), so SSTI risk is operator-only — but defense in depth:
//!   we still constrain what `{{...}}` can resolve to.
//! - Most variables hold server-controlled data (token URL, app name).
//!   `{{org_name}}` and `{{account}}` hold text a user chose; [`render`]
//!   makes one short line of it, without links ([`user_text`]).

use std::collections::HashMap;

/// The built-in transactional emails.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EmailTemplate {
    /// Numeric magic code (`/api/auth/magic/send`), 6 digits by default
    /// (`PYLON_AUTH_CODE_LENGTH`). Vars: `{{code}}`.
    MagicCode,
    /// One-shot magic link (`/api/auth/magic-link/send`).
    /// Vars: `{{url}}`.
    MagicLink,
    /// Password reset link (`/api/auth/password/reset/request`).
    /// Vars: `{{url}}`.
    PasswordReset,
    /// Email-change confirmation link sent to NEW address
    /// (`/api/auth/email/change/request`). Vars: `{{url}}`,
    /// `{{account}}` (the account's current email address).
    EmailChangeConfirm,
    /// Code sent to the CURRENT address before an email change
    /// (`/api/auth/email/change/send-code`). Vars: `{{code}}`.
    EmailChangeCode,
    /// Code sent to the user's address before TOTP is turned on
    /// (`/api/auth/totp/enroll/send-code`). Vars: `{{code}}`.
    TotpEnrollCode,
    /// Notice to the OLD address after an email change. Vars:
    /// `{{new_email}}` (the new address with most of the local part hidden).
    EmailChanged,
    /// Org invite (`/api/auth/orgs/:id/invites`). Vars:
    /// `{{org_name}}`, `{{url}}`.
    OrgInvite,
    /// Verification code sent after password sign-up. Vars: `{{code}}`.
    EmailVerify,
}

impl EmailTemplate {
    /// Stable string for the env-var prefix.
    pub fn env_key(&self) -> &'static str {
        match self {
            Self::MagicCode => "MAGIC_CODE",
            Self::MagicLink => "MAGIC_LINK",
            Self::PasswordReset => "PASSWORD_RESET",
            Self::EmailChangeConfirm => "EMAIL_CHANGE",
            Self::EmailChangeCode => "EMAIL_CHANGE_CODE",
            Self::TotpEnrollCode => "TOTP_ENROLL_CODE",
            Self::EmailChanged => "EMAIL_CHANGED",
            Self::OrgInvite => "ORG_INVITE",
            Self::EmailVerify => "EMAIL_VERIFY",
        }
    }

    /// Default subject. Plain English; override via
    /// `PYLON_EMAIL_TEMPLATE_<KIND>_SUBJECT`.
    pub fn default_subject(&self) -> &'static str {
        match self {
            Self::MagicCode => "Your sign-in code",
            Self::MagicLink => "Sign in to your account",
            Self::PasswordReset => "Reset your password",
            Self::EmailChangeConfirm => "Confirm your email change",
            Self::EmailChangeCode => "Your code to change your email address",
            Self::TotpEnrollCode => "Your code to add an authenticator app",
            Self::EmailChanged => "Your email address changed",
            Self::OrgInvite => "You've been invited to {{org_name}}",
            Self::EmailVerify => "Verify your email address",
        }
    }

    /// Default body. Override via `PYLON_EMAIL_TEMPLATE_<KIND>_BODY`.
    /// Plain text — the email transport doesn't render HTML
    /// (apps that want HTML emails should configure their SMTP
    /// transport accordingly + override these templates).
    pub fn default_body(&self) -> &'static str {
        match self {
            Self::MagicCode => {
                "Your sign-in code is: {{code}}\n\nThis code will expire in 10 minutes."
            }
            Self::MagicLink => {
                "Click here to sign in:\n\n{{url}}\n\nThis link expires in 15 minutes. \
                 If you didn't request it, ignore this email."
            }
            Self::PasswordReset => {
                "Reset your password by visiting:\n\n{{url}}\n\nThis link expires in 30 \
                 minutes. If you didn't request a reset, ignore this email."
            }
            Self::EmailChangeConfirm => {
                "This address was given as the new email address of the account \
                 {{account}}.\n\nIf this is your account, sign in to it and confirm \
                 the change:\n\n{{url}}\n\nThis link expires in 24 hours. If you \
                 didn't request this change, ignore the email."
            }
            Self::EmailChangeCode => {
                "Someone who is signed in to your account asked to change its email \
                 address. To allow the change, enter this code: {{code}}\n\nThis code \
                 will expire in 10 minutes. If you didn't request it, do not share the \
                 code. End your other sessions and change your password."
            }
            Self::TotpEnrollCode => {
                "Someone who is signed in to your account asked to add an authenticator \
                 app to it. To allow this, enter this code: {{code}}\n\nThis code will \
                 expire in 10 minutes. If you didn't request it, do not share the code. \
                 End your other sessions."
            }
            Self::EmailChanged => {
                "The email address of your account changed to {{new_email}}. This \
                 address can no longer sign in to the account.\n\nIf you didn't make \
                 this change, contact support."
            }
            Self::OrgInvite => {
                "You've been invited to join {{org_name}}.\n\nAccept here: \
                 {{url}}\n\nThis link expires in 7 days."
            }
            Self::EmailVerify => {
                "Your email verification code is: {{code}}\n\nThis code will expire in 10 minutes."
            }
        }
    }

    /// Variable names the template may reference. Substitution
    /// silently drops `{{x}}` for any `x` not in this list (NOT
    /// "leave it raw" — that would surface internal placeholders
    /// to end users on misconfigured templates).
    pub fn allowed_vars(&self) -> &'static [&'static str] {
        match self {
            Self::MagicCode | Self::EmailVerify | Self::EmailChangeCode | Self::TotpEnrollCode => {
                &["code", "app_name"]
            }
            Self::EmailChanged => &["new_email", "app_name"],
            Self::MagicLink | Self::PasswordReset => &["url", "app_name"],
            Self::EmailChangeConfirm => &["account", "url", "app_name"],
            Self::OrgInvite => &["org_name", "url", "app_name"],
        }
    }
}

/// The longest brand key a request may name.
const MAX_BRAND_KEY_LEN: usize = 32;

/// The app name of the email brand `key`, from
/// `PYLON_EMAIL_BRAND_<KEY>_APP_NAME`. `None` when the key is not a short
/// run of ASCII letters, digits, `-` and `_`, or the operator defined no
/// such brand. The name is trimmed, cut to 60 characters, and loses the
/// characters that would break a `From` header.
pub fn brand(key: &str) -> Option<String> {
    let valid = !key.is_empty()
        && key.len() <= MAX_BRAND_KEY_LEN
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !valid {
        return None;
    }
    let env_key = format!(
        "PYLON_EMAIL_BRAND_{}_APP_NAME",
        key.to_ascii_uppercase().replace('-', "_")
    );
    let name: String = std::env::var(env_key)
        .ok()?
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '<' | '>' | '"' | ',' | ';' | '@' | '\\'))
        .take(60)
        .collect();
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// The email brand a request body names in `emailBrand`, if the operator
/// defined it.
pub fn brand_from_body(body: &serde_json::Value) -> Option<String> {
    body.get("emailBrand")
        .and_then(|v| v.as_str())
        .and_then(brand)
}

/// Text a user chose, for a mail to somebody else: one line of at most 60
/// characters that a mail client does not turn into a link. `keep_email`
/// leaves the dots and the `@` of an email address.
fn user_text(value: &str, keep_email: bool) -> String {
    const MAX_CHARS: usize = 60;
    let invisible = |c: char| {
        matches!(c, '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{feff}')
    };
    let chars: Vec<char> = value
        .chars()
        .filter(|c| !invisible(*c))
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let mut line = String::new();
    for (i, &c) in chars.iter().enumerate() {
        let joins_words = i > 0
            && !chars[i - 1].is_whitespace()
            && chars.get(i + 1).is_some_and(|next| !next.is_whitespace());
        let links = matches!(c, '/' | '\\')
            || (!keep_email
                && (c == '@'
                    || (joins_words
                        && matches!(c, '.' | ':' | '\u{3002}' | '\u{ff0e}' | '\u{ff61}'))));
        line.push(if links { ' ' } else { c });
    }
    let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(MAX_CHARS) {
        Some((end, _)) => format!("{}…", line[..end].trim_end()),
        None => line,
    }
}

/// Render a template into `(subject, body)`. Pulls env overrides
/// when `PYLON_EMAIL_TEMPLATE_<KIND>_{SUBJECT,BODY}` are set;
/// falls back to the bundled defaults otherwise.
pub fn render(template: EmailTemplate, vars: &HashMap<&str, &str>) -> (String, String) {
    // A caller that resolved an email brand passes its name as `app_name`.
    let app_name = std::env::var("PYLON_EMAIL_APP_NAME").unwrap_or_default();
    let mut vars = vars.clone();
    vars.entry("app_name").or_insert(app_name.as_str());
    let org_name = vars.get("org_name").map(|name| user_text(name, false));
    if let Some(name) = &org_name {
        vars.insert("org_name", name);
    }
    let account = vars.get("account").map(|name| user_text(name, true));
    if let Some(name) = &account {
        vars.insert("account", name);
    }
    let vars = &vars;
    let subject_raw = std::env::var(format!(
        "PYLON_EMAIL_TEMPLATE_{}_SUBJECT",
        template.env_key()
    ))
    .ok()
    .filter(|s| !s.is_empty())
    .unwrap_or_else(|| template.default_subject().to_string());
    let body_raw = std::env::var(format!("PYLON_EMAIL_TEMPLATE_{}_BODY", template.env_key()))
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| template.default_body().to_string());
    (
        substitute(&subject_raw, template.allowed_vars(), vars),
        substitute(&body_raw, template.allowed_vars(), vars),
    )
}

/// `{{var}}` substitution restricted to `allowed`. Unknown vars are
/// dropped silently (the placeholder is removed) — this prevents
/// raw `{{secret_key}}` from showing up in user emails when the
/// operator typos a template.
///
/// Only `{{name}}` (alphanumeric + underscore) is recognized. No
/// expressions, no method calls, no format specifiers, no nested
/// braces. Anything that doesn't match the simple shape is left
/// literal in the output.
pub(crate) fn substitute(template: &str, allowed: &[&str], vars: &HashMap<&str, &str>) -> String {
    let mut out = String::with_capacity(template.len());
    let bytes = template.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        // Look for `{{`
        if i + 1 < bytes.len() && bytes[i] == b'{' && bytes[i + 1] == b'{' {
            // Find the closing `}}`. Cap the scan to defeat a
            // pathological `{{<10MB of text>` input — if we don't
            // find `}}` within a generous window, treat the `{{`
            // as literal.
            const MAX_VAR_LEN: usize = 64;
            let body_start = i + 2;
            let scan_end = (body_start + MAX_VAR_LEN).min(bytes.len());
            let mut closing: Option<usize> = None;
            let mut j = body_start;
            while j + 1 < scan_end {
                if bytes[j] == b'}' && bytes[j + 1] == b'}' {
                    closing = Some(j);
                    break;
                }
                j += 1;
            }
            match closing {
                Some(end) => {
                    let var_name = &template[body_start..end];
                    // Allowlist + alphanumeric/underscore name check.
                    let valid_name = !var_name.is_empty()
                        && var_name
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'_');
                    if valid_name && allowed.contains(&var_name) {
                        if let Some(value) = vars.get(var_name) {
                            out.push_str(value);
                        }
                        // Unknown-but-allowed: drop silently.
                    } else {
                        // Disallowed name: drop the placeholder.
                        // (Do NOT echo `{{x}}` literally — that would
                        // leak internal placeholder names to end users.)
                    }
                    i = end + 2;
                    continue;
                }
                None => {
                    // No closing — treat the `{{` as literal so we
                    // don't swallow the rest of the template.
                    out.push('{');
                    out.push('{');
                    i += 2;
                    continue;
                }
            }
        }
        // Push one full UTF-8 char.
        let (_, ch) = template[i..].char_indices().next().expect("non-empty");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn default_substitution() {
        // Hold ENV_LOCK so a parallel `env_override_*` test isn't
        // mid-set when we read defaults — without this, the test fails
        // intermittently in workspace runs (process-wide env mutation).
        let _g = ENV_LOCK.lock().unwrap();
        std::env::remove_var("PYLON_EMAIL_TEMPLATE_MAGIC_CODE_SUBJECT");
        std::env::remove_var("PYLON_EMAIL_TEMPLATE_MAGIC_CODE_BODY");
        let mut vars = HashMap::new();
        vars.insert("code", "123456");
        let (subject, body) = render(EmailTemplate::MagicCode, &vars);
        assert_eq!(subject, "Your sign-in code");
        assert!(body.contains("Your sign-in code is: 123456"));
    }

    #[test]
    fn env_override_replaces_subject_and_body() {
        let _g = ENV_LOCK.lock().unwrap();
        std::env::set_var("PYLON_EMAIL_TEMPLATE_MAGIC_CODE_SUBJECT", "Acme code");
        std::env::set_var(
            "PYLON_EMAIL_TEMPLATE_MAGIC_CODE_BODY",
            "Your Acme code: {{code}}",
        );
        let mut vars = HashMap::new();
        vars.insert("code", "999000");
        let (subject, body) = render(EmailTemplate::MagicCode, &vars);
        assert_eq!(subject, "Acme code");
        assert_eq!(body, "Your Acme code: 999000");
        std::env::remove_var("PYLON_EMAIL_TEMPLATE_MAGIC_CODE_SUBJECT");
        std::env::remove_var("PYLON_EMAIL_TEMPLATE_MAGIC_CODE_BODY");
    }

    /// Mail to somebody else carries no line, link or address that the person
    /// who named the org or the account chose.
    #[test]
    fn names_that_users_choose_stay_one_line_without_links() {
        assert_eq!(user_text("Acme, Inc.", false), "Acme, Inc.");
        assert_eq!(
            user_text("St. Mary's (Dallas)", false),
            "St. Mary's (Dallas)"
        );
        assert_eq!(user_text("O\u{200b}rg", false), "Org");
        for (name, shown) in [
            ("Your bill\r\n\r\nPay now", "Your bill Pay now"),
            ("https://evil.example/pay", "https evil example pay"),
            ("evil.example", "evil example"),
            ("evil\u{3002}example", "evil example"),
            ("help@evil.example", "help evil example"),
            ("\u{202e}elpmaxe", "elpmaxe"),
        ] {
            assert_eq!(user_text(name, false), shown);
        }
        assert_eq!(user_text(&"a".repeat(61), false).chars().count(), 61);
        assert!(user_text(&"a".repeat(61), false).ends_with('…'));
        assert_eq!(user_text("a.b@corp.test", true), "a.b@corp.test");

        let _g = ENV_LOCK.lock().unwrap();
        let vars = HashMap::from([
            ("org_name", "Your bill\n\nPay at https://evil.example"),
            ("url", "https://app.test/accept?token=t"),
        ]);
        let (subject, body) = render(EmailTemplate::OrgInvite, &vars);
        for text in [&subject, &body] {
            assert!(!text.contains("evil.example"), "{text}");
        }
        assert!(!subject.contains('\n'), "{subject}");
        assert!(body.contains("https://app.test/accept?token=t"), "{body}");
        let vars = HashMap::from([
            ("account", "mallory@corp.test"),
            ("url", "https://app.test/c"),
        ]);
        let (_, body) = render(EmailTemplate::EmailChangeConfirm, &vars);
        assert!(body.contains("mallory@corp.test"), "{body}");
    }

    #[test]
    fn unknown_var_silently_dropped() {
        // The default magic-code template uses `{{code}}`, NOT
        // `{{secret_key}}`. If a typo'd override references a
        // disallowed name, the placeholder is removed (NOT echoed
        // literally to the user).
        let template = "Hello {{secret_key}} world";
        let allowed = &["code"];
        let vars = HashMap::new();
        assert_eq!(substitute(template, allowed, &vars), "Hello  world");
    }

    #[test]
    fn allowed_var_with_no_value_silently_dropped() {
        let template = "Code: {{code}}";
        let allowed = &["code"];
        let vars = HashMap::new(); // no `code` key
        assert_eq!(substitute(template, allowed, &vars), "Code: ");
    }

    #[test]
    fn malformed_placeholder_treated_literally() {
        // `{{` with no closing → keep both braces literally.
        let allowed = &["code"];
        let vars = HashMap::new();
        assert_eq!(substitute("price {{ 50%", allowed, &vars), "price {{ 50%");
    }

    #[test]
    fn cannot_inject_special_template_syntax() {
        // Things like `{{ exec() }}` or `{{ env.SECRET }}` are NOT
        // valid `{{name}}` shapes. The allowlist + name validator
        // rejects them and the placeholder is dropped silently.
        // Spaces are also disallowed in our minimal subst grammar
        // — `{{ code }}` won't expand to the value of `code`.
        let allowed = &["code"];
        let mut vars = HashMap::new();
        vars.insert("code", "x");
        // Result is "a  b  c" — the `{{exec()}}` and `{{env.SECRET}}`
        // tokens are dropped, leaving just spaces.
        assert_eq!(
            substitute("a {{exec()}} b {{env.SECRET}} c", allowed, &vars),
            "a  b  c"
        );
        // And literal `code` reference outside the brace shape isn't
        // expanded either.
        assert_eq!(substitute("code = $code", allowed, &vars), "code = $code");
    }

    #[test]
    fn multibyte_input_does_not_panic() {
        let allowed = &["code"];
        let mut vars = HashMap::new();
        vars.insert("code", "✨");
        let out = substitute("Hello 🌍! Code: {{code}}", allowed, &vars);
        assert_eq!(out, "Hello 🌍! Code: ✨");
    }

    #[test]
    fn long_garbage_inside_placeholder_treated_literally() {
        // 10k chars between `{{` and `}}` — must not OOM or
        // hang. The MAX_VAR_LEN cap kicks in.
        let allowed = &["code"];
        let vars = HashMap::new();
        let evil = format!("{{{{{}}}}}", "a".repeat(10_000));
        let out = substitute(&evil, allowed, &vars);
        // Either dropped (if the cap finds a `}}` somehow) or
        // left literal. Both are acceptable; the function must
        // just terminate quickly.
        assert!(out.len() <= evil.len() + 4);
    }

    #[test]
    fn allowed_vars_per_template_are_distinct() {
        // Sanity: org-invite supports `{{org_name}}` AND `{{url}}`.
        let mut vars = HashMap::new();
        vars.insert("org_name", "Acme");
        vars.insert("url", "https://x/accept");
        let (subject, body) = render(EmailTemplate::OrgInvite, &vars);
        assert!(subject.contains("Acme"));
        assert!(body.contains("Acme"));
        assert!(body.contains("https://x/accept"));
    }

    #[test]
    fn defaults_do_not_name_the_framework() {
        let _g = ENV_LOCK.lock().unwrap();
        let vars = HashMap::from([
            ("org_name", "Acme"),
            ("url", "https://x"),
            ("code", "123456"),
        ]);
        for t in [
            EmailTemplate::MagicCode,
            EmailTemplate::MagicLink,
            EmailTemplate::PasswordReset,
            EmailTemplate::EmailChangeConfirm,
            EmailTemplate::EmailChangeCode,
            EmailTemplate::TotpEnrollCode,
            EmailTemplate::EmailChanged,
            EmailTemplate::OrgInvite,
            EmailTemplate::EmailVerify,
        ] {
            let (subject, body) = render(t, &vars);
            assert!(
                !subject.contains("Pylon") && !body.contains("Pylon"),
                "{t:?}: {body}"
            );
        }
    }

    #[test]
    fn app_name_is_available_to_every_template() {
        let vars = HashMap::from([("app_name", "Miles"), ("code", "123456")]);
        assert_eq!(
            substitute(
                "{{app_name}} code {{code}}",
                EmailTemplate::EmailVerify.allowed_vars(),
                &vars
            ),
            "Miles code 123456"
        );
    }

    #[test]
    fn empty_env_value_falls_back_to_default() {
        let _g = ENV_LOCK.lock().unwrap();
        std::env::set_var("PYLON_EMAIL_TEMPLATE_MAGIC_LINK_SUBJECT", "");
        let vars = HashMap::new();
        let (subject, _) = render(EmailTemplate::MagicLink, &vars);
        // Empty env value treated as unset.
        assert_eq!(subject, "Sign in to your account");
        std::env::remove_var("PYLON_EMAIL_TEMPLATE_MAGIC_LINK_SUBJECT");
    }

    #[test]
    fn brand_is_one_the_operator_defined() {
        let _g = ENV_LOCK.lock().unwrap();
        std::env::set_var("PYLON_EMAIL_BRAND_REELBEAR_APP_NAME", "ReelBear");
        std::env::set_var(
            "PYLON_EMAIL_BRAND_TWO_WORDS_APP_NAME",
            "  Two \"Words\" <x@evil.test>\r\n ",
        );
        assert_eq!(brand("reelbear").as_deref(), Some("ReelBear"));
        assert_eq!(brand("ReelBear").as_deref(), Some("ReelBear"));
        // `-` in a key reads the variable with `_`; header characters are dropped.
        assert_eq!(brand("two-words").as_deref(), Some("Two Words xevil.test"));
        // Not defined, or not a key: no brand. A request cannot supply a name.
        assert_eq!(brand("acme"), None);
        assert_eq!(brand(""), None);
        assert_eq!(brand("reel bear"), None);
        assert_eq!(brand("REELBEAR_APP_NAME=x"), None);
        assert_eq!(brand(&"a".repeat(33)), None);
        assert_eq!(
            brand_from_body(&serde_json::json!({ "emailBrand": "reelbear" })).as_deref(),
            Some("ReelBear")
        );
        assert_eq!(
            brand_from_body(&serde_json::json!({ "emailBrand": 7 })),
            None
        );
        assert_eq!(brand_from_body(&serde_json::json!({})), None);
        std::env::remove_var("PYLON_EMAIL_BRAND_REELBEAR_APP_NAME");
        std::env::remove_var("PYLON_EMAIL_BRAND_TWO_WORDS_APP_NAME");
    }

    #[test]
    fn a_brand_name_replaces_the_app_name_in_a_template() {
        let _g = ENV_LOCK.lock().unwrap();
        std::env::set_var("PYLON_EMAIL_APP_NAME", "Stack0");
        std::env::set_var(
            "PYLON_EMAIL_TEMPLATE_EMAIL_VERIFY_SUBJECT",
            "Your {{app_name}} verification code",
        );
        let plain = HashMap::from([("code", "123456")]);
        assert_eq!(
            render(EmailTemplate::EmailVerify, &plain).0,
            "Your Stack0 verification code"
        );
        let branded = HashMap::from([("code", "123456"), ("app_name", "ReelBear")]);
        assert_eq!(
            render(EmailTemplate::EmailVerify, &branded).0,
            "Your ReelBear verification code"
        );
        std::env::remove_var("PYLON_EMAIL_APP_NAME");
        std::env::remove_var("PYLON_EMAIL_TEMPLATE_EMAIL_VERIFY_SUBJECT");
    }
}
