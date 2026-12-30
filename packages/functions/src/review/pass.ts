// The review pass: `base64url(payload).base64url(signature)`, signed by the
// control plane. The runtime and this script treat it as opaque except for
// two payload fields the toolbar shows: the app's `name` and the expiry
// `exp` (unix seconds). The signature is checked by the server the notes go
// to, never here.

/** sessionStorage key for the pass, shared with the loader. */
export const PASS_KEY = "pylon:review-pass";
/** sessionStorage key for a different pass that came in the URL, until the person answers. */
export const NEXT_PASS_KEY = "pylon:review-pass-next";
/** URL parameter that carries the pass when a person opens the app to review it. */
export const PASS_PARAM = "stack0_review";

export interface PassInfo {
  /** The app's name, for "Reviewing <name>". */
  name: string;
  /** Who reviews: a name or email. */
  person: string;
  /** A guest came through a review link (`via: "link"`), not as a workspace member. */
  guest: boolean;
  /** Unix seconds. */
  exp: number;
}

function base64UrlDecode(text: string): string {
  const padded = text.replace(/-/g, "+").replace(/_/g, "/") + "===".slice((text.length + 3) % 4);
  const binary = atob(padded);
  const bytes = Uint8Array.from(binary, (c) => c.charCodeAt(0));
  return new TextDecoder().decode(bytes);
}

/** What the toolbar may read from a pass, or null when it is not a pass. */
export function readPass(pass: string | null | undefined): PassInfo | null {
  if (!pass || pass.length > 8192) return null;
  const [payload, signature] = pass.split(".");
  if (!payload || !signature) return null;
  try {
    const data = JSON.parse(base64UrlDecode(payload)) as { name?: unknown; slug?: unknown; person?: unknown; via?: unknown; exp?: unknown };
    const exp = typeof data.exp === "number" ? data.exp : NaN;
    if (!Number.isFinite(exp)) return null;
    const name = typeof data.name === "string" && data.name ? data.name : typeof data.slug === "string" ? data.slug : "this app";
    const person = typeof data.person === "string" ? data.person.slice(0, 80) : "";
    return { name: name.slice(0, 80), person, guest: data.via === "link", exp };
  } catch {
    return null;
  }
}

export function passExpired(info: PassInfo, nowMs: number): boolean {
  return info.exp * 1000 <= nowMs;
}

/** The toolbar's label: "Reviewing Acme", or for a guest "Reviewing Acme as Dana". */
export function reviewLabel(info: PassInfo): string {
  return info.guest && info.person ? `Reviewing ${info.name} as ${info.person}` : `Reviewing ${info.name}`;
}
