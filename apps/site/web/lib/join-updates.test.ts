import { afterEach, expect, test } from "bun:test";
import joinUpdates from "../../functions/joinUpdates";

const realFetch = globalThis.fetch;
afterEach(() => {
	globalThis.fetch = realFetch;
});

function join(email: string, upstream: () => Promise<Response>) {
	let calls = 0;
	globalThis.fetch = (async () => {
		calls++;
		return upstream();
	}) as unknown as typeof fetch;
	const ctx = {
		env: {},
		error: (code: string, message: string) => Object.assign(new Error(message), { code }),
	};
	const result = joinUpdates.handler(ctx as never, { email });
	return { result, calls: () => calls };
}

test("an invalid address gets its own error and is not sent on", async () => {
	const { result, calls } = join("notanemail", async () => Response.json({ ok: true }));
	await expect(result).rejects.toMatchObject({ code: "INVALID_EMAIL" });
	expect(calls()).toBe(0);
});

test("a signup that Cloud refuses or that does not reach it fails", async () => {
	const refused = join("a@example.com", async () => new Response("{}", { status: 404 }));
	await expect(refused.result).rejects.toMatchObject({ code: "SIGNUP_FAILED" });
	const down = join("a@example.com", async () => {
		throw new Error("down");
	});
	await expect(down.result).rejects.toMatchObject({ code: "SIGNUP_FAILED" });
});

test("a valid address is accepted", async () => {
	const { result } = join(" A@Example.com ", async () => Response.json({ ok: true }));
	expect(await result).toEqual({ ok: true });
});
