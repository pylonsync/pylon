/**
 * Auth for React Native apps.
 *
 * `@pylonsync/client`'s helpers persist the session through
 * `window.localStorage`, which does not exist on a device. These talk to
 * the same server routes and persist through the AsyncStorage bridge that
 * `init()` registered, which is where the sync engine reads the token.
 *
 * Every function returns after the local session is updated, so the next
 * `useAuth()` / `db.useQuery` sees the new identity.
 */
import { db, getBaseUrl, getReactStorage, storageKey } from "@pylonsync/react";

export interface Session {
  token: string;
  user_id?: string | null;
  expires_at?: string | number | null;
  guest?: boolean;
}

/** How the current user proves that they own the account, see {@link requestEmailChange} and {@link enrollTotp}. */
export type ProofMethod = "totp" | "password" | "email_code" | "recent_sign_in";

export class AuthError extends Error {
  readonly code: string;
  readonly status: number;
  /** The proof the server asks for, on errors from the email change and TOTP routes. */
  readonly method?: ProofMethod;
  constructor(code: string, message: string, status: number, method?: ProofMethod) {
    super(message);
    this.name = "AuthError";
    this.code = code;
    this.status = status;
    this.method = method;
  }
}

function currentToken(): string | null {
  return getReactStorage().get(storageKey("token")) ?? null;
}

async function request<T>(
  method: "GET" | "POST" | "DELETE",
  path: string,
  body?: unknown,
): Promise<T> {
  const headers: Record<string, string> = { accept: "application/json" };
  if (body !== undefined) headers["content-type"] = "application/json";
  const token = currentToken();
  if (token) headers.authorization = `Bearer ${token}`;
  const res = await fetch(`${getBaseUrl()}${path}`, {
    method,
    headers,
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const data = (await res.json().catch(() => ({}))) as T & {
    error?: { code?: string; message?: string; method?: ProofMethod };
  };
  if (!res.ok) {
    throw new AuthError(
      data.error?.code ?? `HTTP_${res.status}`,
      data.error?.message ?? "Request failed",
      res.status,
      data.error?.method,
    );
  }
  return data;
}

/**
 * Store a session token and tell the sync engine the identity changed.
 * The engine wipes the previous identity's replica and re-pulls.
 */
export function persistSession(session: Session): void {
  getReactStorage().set(storageKey("token"), session.token);
  void db.sync.notifySessionChanged();
}

/** Forget the local session without calling the server. */
export function clearSession(): void {
  getReactStorage().remove(storageKey("token"));
  void db.sync.notifySessionChanged();
}

/**
 * Start as an anonymous guest so the app is usable before sign-up. A
 * later sign-in through any method below merges the guest's rows into
 * the real account (the server's anonymous merge).
 */
export function guestSession(): Promise<Session> {
  // Concurrent callers share one request, so the device gets one guest
  // identity instead of one per caller.
  if (guestInFlight) return guestInFlight;
  guestInFlight = request<Session>("POST", "/api/auth/guest", {})
    .then((session) => {
      persistSession(session);
      return session;
    })
    .finally(() => {
      guestInFlight = null;
    });
  return guestInFlight;
}

let guestInFlight: Promise<Session> | null = null;

export interface CodeSent {
  sent: boolean;
  /**
   * Digits in the code that was sent. It is 6 unless the app sets another
   * length, and 12 while someone is guessing codes for this address. Size the
   * input with it. Older servers do not send it.
   */
  codeLength?: number;
}

/** Email a sign-in code. Rate-limited server-side. */
export function sendEmailCode(email: string): Promise<CodeSent> {
  return request<CodeSent>("POST", "/api/auth/magic/send", { email });
}

/** Redeem the emailed code for a session. */
export async function verifyEmailCode(email: string, code: string): Promise<Session> {
  const session = await request<Session>("POST", "/api/auth/magic/verify", {
    email,
    code,
  });
  persistSession(session);
  return session;
}

export async function passwordLogin(email: string, password: string): Promise<Session> {
  const session = await request<Session>("POST", "/api/auth/password/login", {
    email,
    password,
  });
  persistSession(session);
  return session;
}

export interface RegisteredSession extends Session {
  /**
   * Digits in the verification code that was emailed, see
   * {@link CodeSent.codeLength}. Missing when no code was made, and on older
   * servers.
   */
  codeLength?: number;
}

export async function passwordRegister(
  email: string,
  password: string,
): Promise<RegisteredSession> {
  const session = await request<RegisteredSession>("POST", "/api/auth/password/register", {
    email,
    password,
  });
  persistSession(session);
  return session;
}

/**
 * Sign in with an id_token from the platform SDK (Sign in with Apple,
 * Google Sign-In). The server verifies it against the provider's keys
 * (`POST /api/auth/native/<provider>`); the server needs the app's
 * bundle id / client id in PYLON_APPLE_NATIVE_CLIENT_IDS or
 * PYLON_GOOGLE_NATIVE_CLIENT_IDS. `name` is forwarded for Apple, which
 * only reveals it to the app on the first sign-in.
 */
export async function nativeSignIn(
  provider: "apple" | "google",
  idToken: string,
  name?: string | null,
): Promise<Session> {
  const session = await request<Session>("POST", `/api/auth/native/${provider}`, {
    id_token: idToken,
    ...(name ? { name } : {}),
  });
  persistSession(session);
  return session;
}

export interface Me {
  user_id: string | null;
  tenant_id?: string | null;
  is_admin?: boolean;
  roles?: string[];
  guest?: boolean;
}

/** The server's view of the current session, or null when signed out. */
export async function getMe(): Promise<Me | null> {
  if (!currentToken()) return null;
  try {
    return await request<Me>("GET", "/api/auth/me");
  } catch {
    return null;
  }
}

/** Revoke the server session and forget it locally. */
export async function signOut(): Promise<void> {
  if (currentToken()) {
    await request("POST", "/api/auth/logout", {}).catch(() => undefined);
  }
  clearSession();
}

/** One proof that the user owns the account. Omit it when the method is `recent_sign_in`. */
export type AccountProof =
  | { code: string }
  | { currentPassword: string }
  | { emailCode: string };

/**
 * Email a code to the current address of the signed-in user. Use it when the
 * proof method is `email_code`.
 */
export function sendEmailChangeCode(): Promise<CodeSent & { email: string }> {
  return request("POST", "/api/auth/email/change/send-code", {});
}

/**
 * Start an email change. The server mails a link to the new address.
 *
 * Call it without a proof to learn which one the account needs: the server
 * answers with an {@link AuthError} whose `code` is `PROOF_REQUIRED` and whose
 * `method` names the proof. `recent_sign_in` means the user must sign in again.
 */
export function requestEmailChange(
  newEmail: string,
  proof?: AccountProof,
): Promise<{ sent: boolean }> {
  return request("POST", "/api/auth/email/change/request", { newEmail, ...proof });
}

/**
 * Finish an email change with the token from the link. It ends every session
 * and stores the new one the server returns.
 */
export async function confirmEmailChange(token: string): Promise<Session & { email: string }> {
  const session = await request<Session & { email: string }>(
    "POST",
    "/api/auth/email/change/confirm",
    { token },
  );
  persistSession(session);
  return session;
}

export interface TotpEnrollment {
  /** Base32, for manual entry in the authenticator app. */
  secret: string;
  /** `otpauth://` URL. Opening it on the device starts the authenticator app. */
  url: string;
  issuer: string;
  account: string;
}

/** Email a code for {@link enrollTotp} to the current address of the user. */
export function sendTotpEnrollCode(): Promise<CodeSent & { email: string }> {
  return request("POST", "/api/auth/totp/enroll/send-code", {});
}

/**
 * Get a secret for an authenticator app. It counts after {@link verifyTotp}
 * accepted a code from it. Call it without a proof to learn which one the
 * account needs, as with {@link requestEmailChange}. When TOTP is already on,
 * the proof is a current `code`.
 */
export function enrollTotp(proof?: AccountProof): Promise<TotpEnrollment> {
  return request("POST", "/api/auth/totp/enroll", proof ?? {});
}

/** Check a TOTP code or a backup code. The first code of a new secret turns it on. */
export function verifyTotp(code: string): Promise<{ verified: boolean; enrolled: boolean }> {
  return request("POST", "/api/auth/totp/verify", { code });
}

export interface LinkedAccount {
  /** Names the link in {@link unlinkAccount}. */
  id: string;
  provider: string;
  /** The user's id at the provider. */
  account_id: string;
  created_at: number;
}

/** The sign-in providers linked to the current user. */
export async function listLinkedAccounts(): Promise<LinkedAccount[]> {
  const { accounts } = await request<{ accounts: LinkedAccount[] }>("GET", "/api/auth/accounts");
  return accounts;
}

/**
 * Remove a linked provider, by the `id` from {@link listLinkedAccounts}. Fails
 * with `LAST_SIGN_IN_METHOD` when the user has no other way to sign in.
 */
export async function unlinkAccount(id: string): Promise<void> {
  await request("DELETE", `/api/auth/accounts/${encodeURIComponent(id)}`);
}

/**
 * Delete the account: the server revokes every session and API key,
 * removes the provider links, and deletes the User row. Required by the
 * App Store for any app that offers account creation.
 */
export async function deleteAccount(): Promise<void> {
  await request("DELETE", "/api/auth/account");
  clearSession();
}
