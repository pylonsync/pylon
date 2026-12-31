import { afterEach, expect, test } from "bun:test";
import ingestEvent from "../../functions/ingestEvent";

const realFetch = globalThis.fetch;
afterEach(() => {
	globalThis.fetch = realFetch;
});

/** The headers and the body that the relay sends for one visit. */
async function relayed(headers: Record<string, string>) {
	let sent: { url: string; headers: Record<string, string>; body: unknown } | null = null;
	globalThis.fetch = (async (url: string, init: RequestInit) => {
		sent = { url, headers: init.headers as Record<string, string>, body: init.body };
		return Response.json({ ok: true, visitorId: "v1" });
	}) as unknown as typeof fetch;
	const ctx = { env: {}, request: { headers, rawBody: '{"site":"s","path":"/"}' } };
	const answer = await ingestEvent.handler(ctx as never, {});
	return { answer, sent: sent! as { url: string; headers: Record<string, string>; body: unknown } };
}

test("a visit reaches Revtrail with the visitor's address, country and browser", async () => {
	const { answer, sent } = await relayed({
		"user-agent": "Browser/1",
		"cf-connecting-ip": "203.0.113.7",
		"fly-client-ip": "172.70.0.1",
		"cf-ipcountry": "DE",
	});
	expect(sent.url).toBe("https://pylon-revtrail.fly.dev/api/fn/ingestEvent");
	expect(sent.headers["cf-connecting-ip"]).toBe("203.0.113.7");
	expect(sent.headers["cf-ipcountry"]).toBe("DE");
	expect(sent.headers["user-agent"]).toBe("Browser/1");
	expect(sent.body).toBe('{"site":"s","path":"/"}');
	expect(answer).toEqual({ ok: true, visitorId: "v1" });
});

test("without Cloudflare the address comes from Fly", async () => {
	const { sent } = await relayed({ "fly-client-ip": "203.0.113.9" });
	expect(sent.headers["cf-connecting-ip"]).toBe("203.0.113.9");
});
