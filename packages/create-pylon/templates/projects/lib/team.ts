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

const EMAIL = /^[^\s@]+@[^\s@]+\.[^\s@]+$/;

/** The form sign-up compares: trimmed and lowercase. */
export function normalizeEmail(email: string): string {
  return email.trim().toLowerCase();
}

export function isEmail(email: string): boolean {
  return EMAIL.test(email);
}

export function isOwner(email: string | null | undefined): boolean {
  return !!email && OWNERS.includes(normalizeEmail(email));
}
