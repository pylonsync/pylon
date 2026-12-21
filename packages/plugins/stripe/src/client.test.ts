import { afterEach, expect, test } from "bun:test";

import { stripeRequest } from "./client";

// A Stripe call had no time limit, so one slow answer could hold an action
// until the runtime killed it.

const realFetch = globalThis.fetch;
afterEach(() => {
	globalThis.fetch = realFetch;
});

test("a request with timeoutMs is aborted when the time passes", async () => {
	globalThis.fetch = ((_url: string, init?: RequestInit) =>
		new Promise((_resolve, reject) => {
			init?.signal?.addEventListener("abort", () => reject(init.signal?.reason));
		})) as typeof fetch;
	const started = Date.now();
	await expect(
		stripeRequest({ secretKey: "sk_test_x", timeoutMs: 50 }, "GET", "/subscriptions"),
	).rejects.toThrow();
	expect(Date.now() - started).toBeLessThan(2000);
});

test("a request without timeoutMs sends no signal", async () => {
	let signal: AbortSignal | null | undefined = null;
	globalThis.fetch = (async (_url: string, init?: RequestInit) => {
		signal = init?.signal;
		return new Response("{}", { status: 200 });
	}) as typeof fetch;
	await stripeRequest({ secretKey: "sk_test_x" }, "GET", "/subscriptions");
	expect(signal).toBeUndefined();
});
