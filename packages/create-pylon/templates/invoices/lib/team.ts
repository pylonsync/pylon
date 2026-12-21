// Who can use this app. It is invite-only: an account is created only for an
// email in OWNERS, at a domain in TEAM_DOMAINS, or invited from the Team page.
// app.ts passes these to `auth({ signup })`, which enforces them on every
// sign-up route and turns guest sessions off.

/**
 * People who may always sign up. They can also remove teammates on the Team
 * page. create-pylon wrote your email here; add more as lowercase strings.
 */
export const OWNERS: string[] = ["__OWNER_EMAIL__"].filter(Boolean);

/**
 * Domains whose addresses may sign up without an invite, such as
 * "@acme.com". Leave it empty to admit people only by invite.
 */
export const TEAM_DOMAINS: string[] = [];

/** The form sign-up compares: trimmed and lowercase. */
export function normalizeEmail(email: string): string {
  return email.trim().toLowerCase();
}

const bytes = (text: string) => new TextEncoder().encode(text).length;

/**
 * The same rules as the server's sign-up check (`is_plausible_email` in
 * crates/auth), so an invite is accepted only for an address that can sign
 * up: at most 254 bytes, no spaces, control characters or `<>,;`, one `@`,
 * a local part of 1 to 64 bytes, and a domain with a dot and no empty label.
 */
export function isEmail(email: string): boolean {
  if (email === "" || bytes(email) > 254) return false;
  if (/[\s<>,;]/.test(email) || /\p{Cc}/u.test(email)) return false;
  const at = email.indexOf("@");
  if (at === -1) return false;
  const local = email.slice(0, at);
  const domain = email.slice(at + 1);
  return (
    local !== "" &&
    bytes(local) <= 64 &&
    !domain.includes("@") &&
    domain.includes(".") &&
    domain.split(".").every((label) => label !== "")
  );
}

export function isOwner(email: string | null | undefined): boolean {
  return !!email && OWNERS.includes(normalizeEmail(email));
}
