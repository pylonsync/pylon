// Who can use this app. It is invite-only: an account is created only for an
// email in OWNERS, at a domain in TEAM_DOMAINS, or invited from the Team page.
// app.ts passes these to `auth({ signup })`, which enforces them on every
// sign-up route and turns guest sessions off. `joinTeam` applies the same
// lists when it adds a new account to the team.

/**
 * People who may always sign up. They join the team as admins. create-pylon
 * wrote your email here; add more as lowercase strings.
 */
export const OWNERS: string[] = ["__OWNER_EMAIL__"].filter(Boolean);

/**
 * Domains whose addresses may sign up without an invite, such as
 * "@acme.com". They join the team as members. Leave it empty to admit people
 * only by invite. The Settings page shows this list; change it here and
 * deploy.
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

/** True when the email's domain is in TEAM_DOMAINS. The same match as sign-up. */
export function inTeamDomain(email: string | null | undefined): boolean {
  if (!email) return false;
  const address = normalizeEmail(email);
  const at = address.lastIndexOf("@");
  return at !== -1 && TEAM_DOMAINS.map(normalizeEmail).includes(address.slice(at));
}

export type Role = "admin" | "member";

export const ROLES: Array<{ id: Role; label: string; description: string }> = [
  { id: "admin", label: "Admin", description: "Decides requests, invites and removes people, and changes roles." },
  { id: "member", label: "Member", description: "Files requests and comments on them." },
];

export function isRole(value: unknown): value is Role {
  return value === "admin" || value === "member";
}

/**
 * The role an account gets when it joins with no invite: admin for an owner,
 * member for a team domain, and null when the email may not join.
 */
export function roleWithoutInvite(email: string | null | undefined): Role | null {
  if (isOwner(email)) return "admin";
  if (inTeamDomain(email)) return "member";
  return null;
}
