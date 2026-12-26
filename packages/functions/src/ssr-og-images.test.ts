import { afterAll, beforeAll, describe, expect, spyOn, test } from "bun:test";
import http from "node:http";
import type { AddressInfo } from "node:net";
import * as React from "react";
import { fetchPublicImage, isPublicAddress, outsideGuard, withGuardedImages } from "./ssr-og-images";
import { renderOgImage } from "./ssr-og-runtime";

const PNG = Buffer.from(
	"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==",
	"base64",
);

let server: http.Server;
let port = 0;
const hosts: (string | undefined)[] = [];

beforeAll(async () => {
	server = http.createServer((req, res) => {
		hosts.push(req.headers.host);
		if (req.url === "/moved") {
			res.writeHead(302, { Location: "http://169.254.169.254/latest" });
			res.end();
		} else if (req.url === "/slow") {
			res.writeHead(200, { "Content-Type": "image/png" });
			res.write(PNG.subarray(0, 10));
		} else {
			res.writeHead(200, { "Content-Type": "image/png" });
			res.end(PNG);
		}
	});
	await new Promise<void>((ready) => server.listen(0, "127.0.0.1", ready));
	port = (server.address() as AddressInfo).port;
});
afterAll(() => {
	server.closeAllConnections();
	server.close();
});

describe("isPublicAddress", () => {
	test("refuses addresses that only the server can reach", () => {
		for (const ip of [
			"127.0.0.1",
			"10.0.0.5",
			"100.64.0.1",
			"169.254.169.254",
			"172.31.255.255",
			"192.168.1.1",
			"0.0.0.0",
			"255.255.255.255",
			"::1",
			"::",
			"::ffff:169.254.169.254",
			"::ffff:a9fe:a9fe",
			"64:ff9b::a9fe:a9fe",
			"2002:a9fe:a9fe::1",
			"fd00::1",
			"fdaa::3",
			"fe80::1",
			"ff02::1",
			"not-an-ip",
		]) {
			expect([ip, isPublicAddress(ip)]).toEqual([ip, false]);
		}
		for (const ip of ["1.1.1.1", "172.32.0.1", "104.20.23.154", "2606:4700::1111"]) {
			expect([ip, isPublicAddress(ip)]).toEqual([ip, true]);
		}
	});
});

describe("fetchPublicImage", () => {
	const soon = () => Date.now() + 5_000;
	const local = async () => [{ address: "127.0.0.1" }];

	test("resolves the name once and connects to the address it checked", async () => {
		let lookups = 0;
		const lookup = async () => {
			lookups++;
			// A name that points somewhere else on the next lookup.
			return [{ address: lookups === 1 ? "127.0.0.1" : "169.254.169.254" }];
		};
		const res = await fetchPublicImage(`http://img.example:${port}/a.png`, {
			deadline: soon(),
			lookup,
			isAllowed: (ip) => ip === "127.0.0.1",
		});
		expect(res.status).toBe(200);
		expect(Buffer.from(await res.arrayBuffer()).equals(PNG)).toBe(true);
		expect(lookups).toBe(1);
		expect(hosts.at(-1)).toBe(`img.example:${port}`);
	});

	test("refuses a private address, by name or in the URL", async () => {
		const before = hosts.length;
		for (const url of [`http://img.example:${port}/a.png`, `http://127.0.0.1:${port}/a.png`]) {
			expect(fetchPublicImage(url, { deadline: soon(), lookup: local })).rejects.toThrow(
				"SSRF protection",
			);
		}
		const mixed = async () => [{ address: "1.1.1.1" }, { address: "10.0.0.1" }];
		expect(
			fetchPublicImage("http://img.example/", { deadline: soon(), lookup: mixed }),
		).rejects.toThrow("SSRF protection");
		expect(fetchPublicImage("file:///etc/hosts", { deadline: soon() })).rejects.toThrow();
		await new Promise((r) => setTimeout(r, 20));
		expect(hosts.length).toBe(before);
	});

	test("returns a redirect instead of following it", async () => {
		const res = await fetchPublicImage(`http://img.example:${port}/moved`, {
			deadline: soon(),
			lookup: local,
			isAllowed: () => true,
		});
		expect(res.status).toBe(302);
		expect(res.headers.get("location")).toBe("http://169.254.169.254/latest");
	});

	test("stops at the time and size limits", async () => {
		const at = (path: string, over: object) =>
			fetchPublicImage(`http://img.example:${port}${path}`, {
				deadline: soon(),
				lookup: local,
				isAllowed: () => true,
				...over,
			});
		await expect(at("/slow", { deadline: Date.now() + 100 })).rejects.toThrow("timed out");
		await expect(at("/a.png", { maxBytes: 10 })).rejects.toThrow("larger than 10 bytes");
	});
});

describe("withGuardedImages", () => {
	test("ends a render that waits on something else, and refuses its later requests", async () => {
		const request = spyOn(http, "request");
		let resume = () => {};
		let later: Promise<unknown> | undefined;
		try {
			const render = withGuardedImages(async () => {
				// A lookup of Satori's own that does not answer in time.
				await new Promise<void>((done) => {
					resume = done;
				});
				later = fetch("http://1.1.1.1/a.png").catch((e) => e.message);
				return later;
			}, 50);
			expect(await render.catch((e) => e.message)).toContain("too long");
			resume();
			await new Promise((r) => setTimeout(r, 10));
			expect(await later).toBe("Image request timed out");
			expect(request).not.toHaveBeenCalled();
		} finally {
			request.mockRestore();
		}
	});

	test("an image that does not load in time leaves time to draw the card", async () => {
		const request = spyOn(http, "request").mockImplementation(() => {
			throw new Error("no network in this test");
		});
		const card = await withGuardedImages(async () => {
			for (let tries = 0; tries < 200; tries++) {
				const failed = await fetch("http://1.1.1.1/a.png").catch((e) => e.message);
				if (failed === "Image request timed out") return "drawn";
				await new Promise((r) => setTimeout(r, 5));
			}
		}, 500).finally(() => request.mockRestore());
		expect(card).toBe("drawn");
	});
});

describe("renderOgImage", () => {
	const card = (child: React.ReactNode) =>
		React.createElement("div", { style: { display: "flex", width: "100%" } }, child);
	const img = (src: string) => React.createElement("img", { src, width: 10, height: 10 });

	test("does not fetch an image from this machine", async () => {
		const before = hosts.length;
		await expect(renderOgImage(card(img(`http://127.0.0.1:${port}/a.png`)))).rejects.toThrow(
			"SSRF protection",
		);
		expect(hosts.length).toBe(before);
	});

	test("a remote image is requested at the checked address, not with fetch", async () => {
		const request = spyOn(http, "request").mockImplementation(() => {
			throw new Error("no network in this test");
		});
		const plain = globalThis.fetch;
		let fetched = 0;
		globalThis.fetch = (async () => {
			fetched++;
			throw new Error("no network in this test");
		}) as unknown as typeof fetch;
		try {
			await renderOgImage(card(img("http://1.1.1.1/card.png"))).catch(() => {});
			expect(request.mock.calls[0]?.[0]).toMatchObject({ host: "1.1.1.1", port: 80 });
			expect(fetched).toBe(0);
		} finally {
			globalThis.fetch = plain;
			request.mockRestore();
		}
	});

	test("Satori's image requests go through the guard, and the app's do not", async () => {
		const plain = globalThis.fetch;
		const asked: string[] = [];
		globalThis.fetch = (async (input: any, init: any) => {
			asked.push(String(input));
			return plain(input, init);
		}) as typeof fetch;
		try {
			// A component that loads its own data from this machine.
			async function Avatar() {
				const res = await fetch(`http://127.0.0.1:${port}/data`);
				return img(`data:image/png;base64,${Buffer.from(await res.arrayBuffer()).toString("base64")}`);
			}
			const png = await renderOgImage(card(React.createElement(Avatar)));
			expect(png.byteLength).toBeGreaterThan(100);
			expect(asked).toEqual([`http://127.0.0.1:${port}/data`]);
			// The same address, asked for while Satori renders.
			const own = `http://127.0.0.1:${port}/a.png`;
			await expect(withGuardedImages(() => fetch(own))).rejects.toThrow("SSRF protection");
			expect(asked).toHaveLength(1);
			// An app callback that Satori calls.
			await withGuardedImages(() => outsideGuard(() => fetch(own))());
			expect(asked).toHaveLength(2);
		} finally {
			globalThis.fetch = plain;
		}
	});
});
