import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { listApiKeys, revokeApiKey } from "../src/lib/api";

const realFetch = globalThis.fetch;
let status = 200;
let body: unknown = {};

beforeEach(() => {
	globalThis.fetch = (async () =>
		new Response(JSON.stringify(body), {
			status,
			headers: { "content-type": "application/json" },
		})) as typeof fetch;
});

afterEach(() => {
	globalThis.fetch = realFetch;
});

function answer(nextStatus: number, nextBody: unknown) {
	status = nextStatus;
	body = nextBody;
}

describe("API keys", () => {
	test("a key that was not removed is an error", async () => {
		answer(200, { revoked: true });
		expect(await revokeApiKey("k1")).toEqual({ revoked: true });
		answer(200, { revoked: false });
		await expect(revokeApiKey("k1")).rejects.toThrow("not revoked");
		answer(503, {
			error: { code: "API_KEY_STORE_FAILED", message: "Try again." },
		});
		await expect(revokeApiKey("k1")).rejects.toMatchObject({
			code: "API_KEY_STORE_FAILED",
			status: 503,
		});
	});

	test("a list that could not be read is not an empty list", async () => {
		answer(401, { error: { code: "AUTH_REQUIRED", message: "Login required" } });
		expect(await listApiKeys()).toEqual([]);
		answer(503, {
			error: { code: "API_KEY_STORE_FAILED", message: "Try again." },
		});
		await expect(listApiKeys()).rejects.toMatchObject({ status: 503 });
	});
});
