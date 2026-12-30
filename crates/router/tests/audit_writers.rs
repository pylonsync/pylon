//! Every audit action that Pylon defines is written by some route, and the
//! audit log page names it.

use pylon_auth::audit::AuditAction;
use std::path::Path;

/// The next action in the list. The match has no wildcard, so a new action
/// does not compile until it is in the list.
fn next(action: &AuditAction) -> Option<AuditAction> {
    use AuditAction::*;
    Some(match action {
        SignIn => SignOut,
        SignOut => SignInFailed,
        SignInFailed => SignUp,
        SignUp => PasswordChange,
        PasswordChange => PasswordReset,
        PasswordReset => EmailChange,
        EmailChange => TotpEnroll,
        TotpEnroll => TotpDisable,
        TotpDisable => TotpBackupCodesRegenerate,
        TotpBackupCodesRegenerate => PasskeyRegister,
        PasskeyRegister => PasskeyRevoke,
        PasskeyRevoke => ApiKeyCreate,
        ApiKeyCreate => ApiKeyRevoke,
        ApiKeyRevoke => OauthLink,
        OauthLink => OauthUnlink,
        OauthUnlink => OrgCreate,
        OrgCreate => OrgDelete,
        OrgDelete => OrgInviteSend,
        OrgInviteSend => OrgInviteAccept,
        OrgInviteAccept => OrgMemberRemove,
        OrgMemberRemove => OrgRoleChange,
        OrgRoleChange => AccountDelete,
        AccountDelete => AnonymousMerge,
        AnonymousMerge | Custom(_) => return None,
    })
}

/// The router's own code, without the test modules at the end of a file.
fn sources(dir: &Path, out: &mut String) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            let text = std::fs::read_to_string(&path).unwrap();
            let code = text.split("\nmod tests {").next().unwrap();
            for line in code.lines() {
                if !line.trim_start().starts_with("//") {
                    out.push_str(line);
                    out.push('\n');
                }
            }
        }
    }
}

#[test]
fn every_action_has_a_writer_and_a_line_in_the_docs() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut code = String::new();
    sources(&root.join("src"), &mut code);
    let docs =
        std::fs::read_to_string(root.join("../../apps/docs/concepts/audit-log.mdx")).unwrap();

    let mut action = Some(AuditAction::SignIn);
    let mut seen = 0;
    while let Some(a) = action {
        let used = format!("AuditAction::{a:?}");
        let written = code.match_indices(&used).any(|(at, _)| {
            !code[at + used.len()..].starts_with(|c: char| c.is_ascii_alphanumeric())
        });
        assert!(written, "nothing writes {a:?}");
        assert!(
            docs.contains(&format!("`{}`", a.as_str())),
            "audit-log.mdx does not name `{}`",
            a.as_str()
        );
        seen += 1;
        action = next(&a);
    }
    assert_eq!(seen, 24);
}
