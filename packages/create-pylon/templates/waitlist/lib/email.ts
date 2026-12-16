// The email rules for joinWaitlist and the signup form. They follow the
// server's sign-up check (`is_plausible_email` in crates/auth): at most 254
// bytes, no spaces, control characters or `<>,;`, one `@`, a local part of 1
// to 64 bytes, and a domain with a dot and no empty label ("a@b..com" fails).

const bytes = (text: string) => new TextEncoder().encode(text).length;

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

/** The address trimmed and lowercased, or null when it is not an email. */
export function normalizeEmail(raw: string): string | null {
  const email = raw.trim().toLowerCase();
  return isEmail(email) ? email : null;
}
