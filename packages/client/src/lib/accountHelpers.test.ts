import { afterEach, expect, mock, test } from "bun:test";

mock.module("@pylonsync/react", () => ({
	db: { sync: { notifySessionChanged: async () => {} } },
	getBaseUrl: () => "http://test.invalid",
	storageKey: (k: string) => `pylon:test:${k}`,
}));

const { ApiError, enrollTotp, listLinkedAccounts, requestEmailChange, unlinkAccount } =
	await import("./api");

const realFetch = globalThis.fetch;
afterEach(() => {
	globalThis.fetch = realFetch;
});

function answer(status: number, body: unknown) {
	const calls: { url: string; init?: RequestInit }[] = [];
	globalThis.fetch = (async (url: string, init?: RequestInit) => {
		calls.push({ url: String(url), init });
		return new Response(JSON.stringify(body), { status });
	}) as typeof fetch;
	return calls;
}

test("the error of an email change names the proof the account needs", async () => {
	answer(401, { error: { code: "PROOF_REQUIRED", message: "Prove it.", method: "password" } });
	const err = await requestEmailChange("new@example.com").catch((e) => e);
	expect(err).toBeInstanceOf(ApiError);
	expect([err.code, err.method]).toEqual(["PROOF_REQUIRED", "password"]);
});

test("the proof goes in the body next to the new address", async () => {
	const calls = answer(200, { sent: true });
	await requestEmailChange("new@example.com", { emailCode: "123456" });
	expect(JSON.parse(String(calls[0]?.init?.body))).toEqual({
		newEmail: "new@example.com",
		emailCode: "123456",
	});
});

test("TOTP enrollment names and sends the proof", async () => {
	answer(401, { error: { code: "PROOF_REQUIRED", message: "Prove it.", method: "email_code" } });
	const err = await enrollTotp().catch((e) => e);
	expect([err.code, err.method]).toEqual(["PROOF_REQUIRED", "email_code"]);

	const calls = answer(200, { secret: "s", url: "otpauth://x", issuer: "i", account: "a" });
	await enrollTotp({ emailCode: "123456" });
	expect(calls[0]?.url).toBe("http://test.invalid/api/auth/totp/enroll");
	expect(JSON.parse(String(calls[0]?.init?.body))).toEqual({ emailCode: "123456" });
});

test("linked accounts are listed and removed by id", async () => {
	const account = { id: "acc_1", provider: "google", account_id: "g1", created_at: 1 };
	answer(200, { accounts: [account] });
	expect(await listLinkedAccounts()).toEqual([account]);

	const calls = answer(200, { unlinked: true });
	await unlinkAccount("a/b");
	expect(calls[0]?.url).toBe("http://test.invalid/api/auth/accounts/a%2Fb");
	expect(calls[0]?.init?.method).toBe("DELETE");
});
