"use client";

import { db, getBaseUrl, storageKey } from "@pylonsync/react";

export interface AuthProvider {
	provider: string;
	auth_url: string;
}

export interface SessionResponse {
	token: string;
	user_id: string;
	expires_at?: number;
}

export interface OrgSummary {
	id: string;
	name: string;
	role: "owner" | "admin" | "member" | string;
	created_at: number;
}

/** How the current user proves that they own the account, see {@link requestEmailChange} and {@link enrollTotp}. */
export type ProofMethod = "totp" | "password" | "email_code" | "recent_sign_in";

class ApiError extends Error {
	code: string;
	status: number;
	/** The proof the server asks for, on errors from the email change and TOTP routes. */
	method?: ProofMethod;
	constructor(code: string, message: string, status: number, method?: ProofMethod) {
		super(message);
		this.code = code;
		this.status = status;
		this.method = method;
	}
}

// Turn a non-2xx Response into an ApiError, pulling the stable error `code` and
// human `message` out of Pylon's error envelope. The server returns
// `{ "error": { "code": "...", "message": "..." } }`; older/other endpoints may
// send a flat `{ "error": "CODE", "message": "..." }`. Handle both so callers
// always get a real `.code` to branch on (not "Bad Request").
async function throwApiError(res: Response): Promise<never> {
	const payload = (await res.json().catch(() => ({}))) as {
		error?: { code?: string; message?: string; method?: ProofMethod } | string;
		code?: string;
		message?: string;
	};
	const nested =
		payload && typeof payload.error === "object" ? payload.error : null;
	const code =
		nested?.code ??
		(typeof payload?.error === "string" ? payload.error : undefined) ??
		payload?.code ??
		`HTTP_${res.status}`;
	const message =
		nested?.message ?? payload?.message ?? res.statusText ?? "request failed";
	throw new ApiError(code, message, res.status, nested?.method);
}

const DEFAULT_API_TIMEOUT_MS = 30_000;
const GUEST_SESSION_TIMEOUT_MS = 15_000;

async function fetchJsonWithTimeout<T>(
	url: string,
	init: RequestInit,
	timeoutMs = DEFAULT_API_TIMEOUT_MS,
): Promise<T> {
	const controller = new AbortController();
	const timer = setTimeout(() => {
		const err = new Error(`Request timed out after ${timeoutMs}ms`);
		err.name = "TimeoutError";
		controller.abort(err);
	}, timeoutMs);
	try {
		const res = await fetch(url, { ...init, signal: controller.signal });
		if (!res.ok) await throwApiError(res);
		return (await res.json()) as T;
	} finally {
		clearTimeout(timer);
	}
}

async function post<T>(path: string, body: unknown): Promise<T> {
	return fetchJsonWithTimeout<T>(`${getBaseUrl()}${path}`, {
		method: "POST",
		credentials: "include",
		headers: { "content-type": "application/json" },
		body: JSON.stringify(body),
	});
}

async function get<T>(path: string): Promise<T> {
	return fetchJsonWithTimeout<T>(`${getBaseUrl()}${path}`, {
		method: "GET",
		credentials: "include",
	});
}

/**
 * Mint a guest session if the browser doesn't already have a Pylon
 * token. Idempotent — calling repeatedly is a no-op once a session
 * exists. Designed for zero-auth demos (`<EnsureGuest>` is the
 * component wrapper); apps that need real users should use `<SignIn>`
 * instead.
 *
 * Each browser gets its own anonymous `user_id`, so multi-tab demos
 * still observe live sync across tabs sharing the same guest. To
 * reset (e.g. "switch identity"), clear the token from storage and
 * call this again.
 */
export function ensureGuestSession(): Promise<SessionResponse | null> {
	if (typeof window === "undefined") return Promise.resolve(null);
	const existing = window.localStorage?.getItem(storageKey("token"));
	if (existing) return Promise.resolve(null);
	// Concurrent callers (two <EnsureGuest> mounts, StrictMode's double
	// effect) share one request, so the browser gets one guest identity.
	if (guestInFlight) return guestInFlight;
	guestInFlight = mintGuestSession().finally(() => {
		guestInFlight = null;
	});
	return guestInFlight;
}

let guestInFlight: Promise<SessionResponse | null> | null = null;

async function mintGuestSession(): Promise<SessionResponse | null> {
	const controller = new AbortController();
	const timer = setTimeout(() => {
		const err = new Error(`Request timed out after ${GUEST_SESSION_TIMEOUT_MS}ms`);
		err.name = "TimeoutError";
		controller.abort(err);
	}, GUEST_SESSION_TIMEOUT_MS);
	try {
		const res = await fetch(`${getBaseUrl()}/api/auth/guest`, {
			method: "POST",
			credentials: "include",
			signal: controller.signal,
		});
		if (!res.ok) return null;
		const body = (await res.json()) as SessionResponse;
		persistSession(body);
		return body;
	} catch {
		return null;
	} finally {
		clearTimeout(timer);
	}
}

export async function listAuthProviders(): Promise<AuthProvider[]> {
	try {
		return await get<AuthProvider[]>("/api/auth/providers");
	} catch {
		// Older binaries may not expose this — render with no OAuth buttons.
		return [];
	}
}

/**
 * The URL that starts an OAuth sign-in. Navigate the browser to it. The server
 * sets a cookie there and finishes the sign-in only in the same browser.
 */
export function oauthStartUrl(provider: string, callback: string): string {
	const params = new URLSearchParams({ callback, redirect: "1" });
	return `${getBaseUrl()}/api/auth/login/${encodeURIComponent(provider)}?${params}`;
}

export interface CodeSent {
	sent: true;
	/**
	 * Digits in the code that was sent. It is 6 unless the app sets another
	 * length, and 12 while someone is guessing codes for this address. Size the
	 * input with it. Older servers do not send it.
	 */
	codeLength?: number;
}

export async function sendMagicLink(
	email: string,
	captchaToken?: string,
): Promise<CodeSent> {
	return post("/api/auth/magic/send", { email, captchaToken });
}

export async function verifyMagicLink(
	email: string,
	code: string,
): Promise<SessionResponse> {
	return post("/api/auth/magic/verify", { email, code });
}

export interface RegisterResponse extends SessionResponse {
	/**
	 * Digits in the verification code that was emailed, see
	 * {@link CodeSent.codeLength}. Missing when no code was made, and on older
	 * servers.
	 */
	codeLength?: number;
}

export async function passwordRegister(input: {
	email: string;
	password: string;
	displayName?: string;
	captchaToken?: string;
}): Promise<RegisterResponse> {
	return post("/api/auth/password/register", input);
}

export async function passwordLogin(input: {
	email: string;
	password: string;
}): Promise<SessionResponse> {
	return post("/api/auth/password/login", input);
}

/**
 * Persist a freshly-minted session locally + tell the sync engine to
 * re-fetch /api/auth/me so cached `useSession()` consumers re-render
 * immediately. Components call this after successful sign-in/sign-up.
 */
export function persistSession(session: SessionResponse): void {
	try {
		if (typeof window !== "undefined" && window.localStorage) {
			window.localStorage.setItem(storageKey("token"), session.token);
		}
	} catch {
		// localStorage can throw (private mode, quota, etc.) — fall through
		// and let the sync engine pick up the token on next start.
	}
	void db.sync.notifySessionChanged();
}

export async function listOrgs(): Promise<OrgSummary[]> {
	try {
		return await get<OrgSummary[]>("/api/auth/orgs");
	} catch {
		return [];
	}
}

export async function createOrg(name: string): Promise<OrgSummary> {
	return post<OrgSummary>("/api/auth/orgs", { name });
}

/** Rename an org. Server gates this to owners + admins (`can_manage_members`). */
export async function renameOrg(
	orgId: string,
	name: string,
): Promise<{ id: string; name: string }> {
	return req<{ id: string; name: string }>("PATCH", `/api/auth/orgs/${orgId}`, {
		name,
	});
}

/** Delete an org and its memberships + invites. Server gates this to owners
 *  (`can_delete_org`). Irreversible. */
export async function deleteOrg(orgId: string): Promise<{ deleted: boolean }> {
	return req<{ deleted: boolean }>("DELETE", `/api/auth/orgs/${orgId}`);
}

export interface OrgMember {
	user_id: string;
	role: string;
	joined_at: number;
	/** Member's email, joined server-side from the User entity. `null` if the
	 *  User row is missing or has no email. */
	email: string | null;
	/** Member's display name (displayName / name / fullName), if set. */
	name: string | null;
	/** OAuth profile picture from the member's most recent provider login.
	 *  `null` for password/magic-link users — render an initials fallback.
	 *  Absent on servers older than 0.4.2. */
	avatar_url?: string | null;
}

export async function listOrgMembers(orgId: string): Promise<OrgMember[]> {
	try {
		return await get<OrgMember[]>(`/api/auth/orgs/${orgId}/members`);
	} catch {
		return [];
	}
}

export async function updateMemberRole(
	orgId: string,
	userId: string,
	role: string,
): Promise<{ updated: boolean; role: string }> {
	return req<{ updated: boolean; role: string }>(
		"PUT",
		`/api/auth/orgs/${orgId}/members/${userId}`,
		{ role },
	);
}

export async function removeMember(
	orgId: string,
	userId: string,
): Promise<{ removed: boolean }> {
	return req<{ removed: boolean }>(
		"DELETE",
		`/api/auth/orgs/${orgId}/members/${userId}`,
	);
}

export interface PendingInvite {
	id: string;
	email: string;
	role: string;
	token_prefix: string;
	invited_by: string;
	created_at: number;
	expires_at: number;
}

export interface InviteResult {
	id: string;
	email: string;
	role: string;
	expires_at: number;
	accept_url: string;
	/** Dev mode only — full token so the inviter can copy/paste when
	 *  the email transport isn't configured. */
	token?: string;
}

export async function listInvites(orgId: string): Promise<PendingInvite[]> {
	try {
		return await get<PendingInvite[]>(`/api/auth/orgs/${orgId}/invites`);
	} catch {
		return [];
	}
}

export async function createInvite(
	orgId: string,
	email: string,
	role: string,
): Promise<InviteResult> {
	return post<InviteResult>(`/api/auth/orgs/${orgId}/invites`, { email, role });
}

export async function revokeInvite(
	orgId: string,
	inviteId: string,
): Promise<{ revoked: boolean }> {
	return req<{ revoked: boolean }>(
		"DELETE",
		`/api/auth/orgs/${orgId}/invites/${inviteId}`,
	);
}

export async function acceptInvite(
	token: string,
): Promise<{ org_id: string; role: string }> {
	return post<{ org_id: string; role: string }>(
		`/api/auth/invites/${encodeURIComponent(token)}/accept`,
		{},
	);
}

/** A pending invite addressed to the signed-in user's email. */
export interface MyInvite {
	id: string;
	org_id: string;
	email: string;
	role: string;
	invited_by: string;
	created_at: number;
	expires_at: number;
}

/**
 * Pending invites for the signed-in user's verified email, across orgs.
 * Rejects with `EMAIL_NOT_VERIFIED` until the User row has `emailVerified`.
 */
export async function myInvites(): Promise<MyInvite[]> {
	return get<MyInvite[]>("/api/auth/invites/mine");
}

/** Accept an invite from {@link myInvites} without the emailed token. */
export async function acceptInviteById(
	inviteId: string,
): Promise<{ org_id: string; role: string }> {
	return post<{ org_id: string; role: string }>(
		`/api/auth/invites/by-id/${encodeURIComponent(inviteId)}/accept`,
		{},
	);
}

export interface ConnectionAuthUrl {
	url: string;
}

export async function connectionAuthUrl(
	name: string,
	postRedirect?: string,
): Promise<ConnectionAuthUrl> {
	return post<ConnectionAuthUrl>(
		`/api/connections/${encodeURIComponent(name)}/auth-url`,
		postRedirect ? { post_redirect: postRedirect } : {},
	);
}

export interface ActiveSession {
	/** Names the sign-in in {@link revokeSession}. It is not a credential. */
	id: string;
	/** True for the session that made the request. */
	current: boolean;
	token_prefix: string;
	user_id: string;
	device?: string;
	created_at: number;
	expires_at: number;
}

export async function listActiveSessions(): Promise<ActiveSession[]> {
	try {
		return await get<ActiveSession[]>("/api/auth/sessions");
	} catch {
		return [];
	}
}

/** End one sign-in of the current user, by the `id` from {@link listActiveSessions}. */
export async function revokeSession(id: string): Promise<{ revoked: boolean }> {
	return req<{ revoked: boolean }>("DELETE", `/api/auth/sessions/${encodeURIComponent(id)}`);
}

export async function revokeAllSessions(): Promise<{ revoked_count: number }> {
	return req<{ revoked_count: number }>("DELETE", "/api/auth/sessions");
}

/** What a password change or reset removed, with the session that replaces the old one. */
export interface RevokedCredentials extends SessionResponse {
	revoked_sessions: number;
	revoked_oidc_grants: number;
	revoked_trusted_devices: number;
	revoked_api_keys: number;
	revoked_passkeys: number;
	unlinked_accounts: number;
	removed_connections: number;
	revoked_pending_tokens: number;
}

export interface PasswordChanged extends RevokedCredentials {
	changed: true;
	remaining_api_keys: number;
	remaining_passkeys: number;
	remaining_accounts: number;
}

/**
 * Change the password and end every other session. API keys, passkeys and
 * linked accounts stay unless `revokeCredentials` is true; the response counts
 * the ones that remain. The old session ends too: pass the result to
 * {@link persistSession}.
 */
export async function changePassword(input: {
	currentPassword: string;
	newPassword: string;
	revokeCredentials?: boolean;
}): Promise<PasswordChanged> {
	return post("/api/auth/password/change", input);
}

export async function requestPasswordReset(
	email: string,
	captchaToken?: string,
): Promise<{ sent: true }> {
	return post("/api/auth/password/reset/request", { email, captchaToken });
}

export async function completePasswordReset(input: {
	token: string;
	newPassword: string;
}): Promise<RevokedCredentials & { reset: true }> {
	return post("/api/auth/password/reset/complete", input);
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
export async function sendEmailChangeCode(): Promise<CodeSent & { email: string }> {
	return post("/api/auth/email/change/send-code", {});
}

/**
 * Start an email change. The server mails a link to the new address.
 *
 * Call it without a proof to learn which one the account needs: the server
 * answers with an {@link ApiError} whose `code` is `PROOF_REQUIRED` and whose
 * `method` names the proof. `recent_sign_in` means the user must sign in again.
 */
export async function requestEmailChange(
	newEmail: string,
	proof?: AccountProof,
): Promise<{ sent: true }> {
	return post("/api/auth/email/change/request", { newEmail, ...proof });
}

/**
 * Finish an email change with the token from the link. It ends every session
 * and returns a new one: pass the result to {@link persistSession}.
 */
export async function confirmEmailChange(
	token: string,
): Promise<SessionResponse & { changed: true; email: string }> {
	return post("/api/auth/email/change/confirm", { token });
}

export interface TotpEnrollment {
	/** Base32, for manual entry in the authenticator app. */
	secret: string;
	/** `otpauth://` URL for the QR code. */
	url: string;
	issuer: string;
	account: string;
}

/** Email a code for {@link enrollTotp} to the current address of the user. */
export async function sendTotpEnrollCode(): Promise<CodeSent & { email: string }> {
	return post("/api/auth/totp/enroll/send-code", {});
}

/**
 * Get a secret for an authenticator app. It counts after {@link verifyTotp}
 * accepted a code from it. Call it without a proof to learn which one the
 * account needs, as with {@link requestEmailChange}. When TOTP is already on,
 * the proof is a current `code`.
 */
export async function enrollTotp(proof?: AccountProof): Promise<TotpEnrollment> {
	return post("/api/auth/totp/enroll", proof ?? {});
}

/** Check a TOTP code or a backup code. The first code of a new secret turns it on. */
export async function verifyTotp(
	code: string,
	options?: { trustDevice?: boolean },
): Promise<{ verified: true; enrolled: boolean; trust_device: boolean }> {
	return post("/api/auth/totp/verify", { code, trust_device: options?.trustDevice });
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
	const { accounts } = await get<{ accounts: LinkedAccount[] }>("/api/auth/accounts");
	return accounts;
}

/**
 * Remove a linked provider, by the `id` from {@link listLinkedAccounts}. Fails
 * with `LAST_SIGN_IN_METHOD` when the user has no other way to sign in.
 */
export async function unlinkAccount(id: string): Promise<{ unlinked: true }> {
	return req("DELETE", `/api/auth/accounts/${encodeURIComponent(id)}`);
}

export interface ApiKeySummary {
	id: string;
	prefix: string;
	name: string;
	scopes?: string | null;
	expires_at?: number | null;
	last_used_at?: number | null;
	created_at: number;
}

export interface ApiKeyCreated extends ApiKeySummary {
	/** Shown once on creation. Never returned again. */
	key: string;
}

/** Empty when nobody is signed in. Throws when the list could not be read. */
export async function listApiKeys(): Promise<ApiKeySummary[]> {
	try {
		return await get<ApiKeySummary[]>("/api/auth/api-keys");
	} catch (err) {
		if (err instanceof ApiError && err.status === 401) return [];
		throw err;
	}
}

export async function createApiKey(input: {
	name: string;
	scopes?: string;
	expiresAt?: number;
}): Promise<ApiKeyCreated> {
	return post<ApiKeyCreated>("/api/auth/api-keys", {
		name: input.name,
		scopes: input.scopes,
		expires_at: input.expiresAt,
	});
}

/** Throws when the server did not remove the key. */
export async function revokeApiKey(
	id: string,
): Promise<{ revoked: boolean }> {
	const answer = await req<{ revoked: boolean }>(
		"DELETE",
		`/api/auth/api-keys/${encodeURIComponent(id)}`,
	);
	if (answer.revoked !== true) {
		throw new ApiError(
			"API_KEY_NOT_REVOKED",
			"The key was not revoked. Try again.",
			500,
		);
	}
	return answer;
}

async function req<T>(
	method: "PUT" | "PATCH" | "DELETE",
	path: string,
	body?: unknown,
): Promise<T> {
	return fetchJsonWithTimeout<T>(`${getBaseUrl()}${path}`, {
		method,
		credentials: "include",
		headers: body ? { "content-type": "application/json" } : undefined,
		body: body ? JSON.stringify(body) : undefined,
	});
}

export { ApiError };
