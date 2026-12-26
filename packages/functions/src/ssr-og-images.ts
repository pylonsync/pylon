// Remote images in OpenGraph cards.
//
// A card can draw an image whose URL a user stored, so the server must not
// fetch it from an address that only the server can reach. Satori checks the
// host of an image and each redirect before it calls the global fetch, but
// that fetch resolves the name again, and it has no time or size limit. While
// Satori renders, its fetches go to `fetchPublicImage` instead: it resolves
// the name once, connects to the address it checked, and stops at the limits.
// Satori's own lookups have no time limit, so the render has one too.

import { AsyncLocalStorage } from "node:async_hooks";
import { lookup as dnsLookup } from "node:dns/promises";
import http from "node:http";
import https from "node:https";
import { BlockList, isIP } from "node:net";

/** Time for Satori to render one card, its remote images included. */
const RENDER_TIMEOUT_MS = 10_000;
/** The part of that time kept for drawing the card without an image that did
 *  not load in time. */
const DRAW_SHARE = 0.1;
/** Largest remote image. */
const MAX_IMAGE_BYTES = 10 * 1024 * 1024;

// The same ranges as crates/core/src/net_guard.rs, and the IPv6 ranges that
// carry an IPv4 address in them.
const blocked = new BlockList();
for (const [net, bits] of [
	["0.0.0.0", 8],
	["10.0.0.0", 8],
	["100.64.0.0", 10],
	["127.0.0.0", 8],
	["169.254.0.0", 16],
	["172.16.0.0", 12],
	["192.0.0.0", 24],
	["192.0.2.0", 24],
	["192.168.0.0", 16],
	["198.18.0.0", 15],
	["198.51.100.0", 24],
	["203.0.113.0", 24],
	["224.0.0.0", 3],
] as const) {
	blocked.addSubnet(net, bits, "ipv4");
}
// Every public IPv6 address is in 2000::/3.
const publicV6 = new BlockList();
publicV6.addSubnet("2000::", 3, "ipv6");
const embeddedV4 = new BlockList();
embeddedV4.addSubnet("2002::", 16, "ipv6"); // 6to4
embeddedV4.addSubnet("2001::", 32, "ipv6"); // Teredo
embeddedV4.addSubnet("2001:db8::", 32, "ipv6"); // documentation

/** Whether `ip` is an address of the public internet. */
export function isPublicAddress(ip: string): boolean {
	const family = isIP(ip);
	if (family === 4) return !blocked.check(ip, "ipv4");
	if (family === 6) return publicV6.check(ip, "ipv6") && !embeddedV4.check(ip, "ipv6");
	return false;
}

export interface ImageFetchOptions {
	/** Milliseconds since the epoch at which the request ends. */
	deadline: number;
	/** Injected by tests. */
	lookup?: (host: string) => Promise<{ address: string }[]>;
	isAllowed?: (ip: string) => boolean;
	maxBytes?: number;
}

/**
 * Fetch one image URL over a connection to an address that was checked. It
 * does not follow a redirect: the caller gets the 3xx and asks for the next
 * URL, which is checked in the same way.
 */
export async function fetchPublicImage(
	source: string,
	options: ImageFetchOptions,
): Promise<Response> {
	if (Date.now() >= options.deadline) throw new Error("Image request timed out");
	const url = new URL(source);
	if (url.protocol !== "http:" && url.protocol !== "https:") {
		throw new Error(`Image URL is not http or https: ${source}`);
	}
	const host = url.hostname.replace(/^\[|\]$/g, "");
	const lookup = options.lookup ?? ((name: string) => dnsLookup(name, { all: true }));
	const allowed = options.isAllowed ?? isPublicAddress;
	const found = isIP(host)
		? [{ address: host }]
		: await withDeadline(lookup(host), options.deadline);
	// As Satori does, refuse a name when any of its addresses is private.
	if (found.length === 0 || !found.every((a) => allowed(a.address))) {
		// Satori fails the card on an error with these words.
		throw new Error(`Image source resolves to a blocked address (SSRF protection): ${source}`);
	}
	let failure: unknown;
	for (const { address } of found) {
		try {
			return await request(url, host, address, options);
		} catch (e) {
			failure = e;
			if ((e as { code?: string })?.code === undefined) break;
		}
	}
	throw failure;
}

function timeLeft(deadline: number): number {
	return Math.max(1, deadline - Date.now());
}

function withDeadline<T>(
	work: Promise<T>,
	deadline: number,
	message = "Image request timed out",
): Promise<T> {
	let timer: ReturnType<typeof setTimeout>;
	const late = new Promise<never>((_, reject) => {
		timer = setTimeout(() => reject(new Error(message)), timeLeft(deadline));
	});
	return Promise.race([work, late]).finally(() => clearTimeout(timer));
}

function request(
	url: URL,
	host: string,
	address: string,
	options: ImageFetchOptions,
): Promise<Response> {
	const maxBytes = options.maxBytes ?? MAX_IMAGE_BYTES;
	const secure = url.protocol === "https:";
	let req: http.ClientRequest | undefined;
	const answer = new Promise<Response>((resolve, reject) => {
		req = (secure ? https : http).request(
			{
				host: address,
				port: url.port || (secure ? 443 : 80),
				path: url.pathname + url.search,
				// The certificate is checked against the name in the URL.
				...(secure && !isIP(host) ? { servername: host } : {}),
				headers: { Host: url.host, Accept: "image/*", "Accept-Encoding": "identity" },
				agent: false,
			},
			(res) => {
				const status = res.statusCode ?? 502;
				const headers = new Headers();
				for (const name of ["content-type", "location"] as const) {
					const value = res.headers[name];
					if (value) headers.set(name, value);
				}
				const encoding = res.headers["content-encoding"];
				if (status < 200 || status >= 300) {
					res.destroy();
					resolve(new Response(null, { status: status < 200 ? 502 : status, headers }));
					return;
				}
				if (encoding && encoding !== "identity") {
					reject(new Error(`Image has an unsupported encoding: ${encoding}`));
					return;
				}
				const chunks: Buffer[] = [];
				let size = 0;
				res.on("data", (chunk: Buffer) => {
					size += chunk.length;
					if (size > maxBytes) {
						reject(new Error(`Image is larger than ${maxBytes} bytes`));
						return;
					}
					chunks.push(chunk);
				});
				res.on("error", reject);
				res.on("aborted", () => reject(new Error("Image response broke off")));
				res.on("end", () => {
					const empty = status === 204 || status === 205;
					resolve(new Response(empty ? null : Buffer.concat(chunks), { status, headers }));
				});
			},
		);
		req.on("error", reject);
		req.end();
	});
	// Close the connection on every way out: done, refused, or out of time.
	return withDeadline(answer, options.deadline).finally(() => req?.destroy());
}

const rendering = new AsyncLocalStorage<{ deadline: number }>();
let guardedFetch: typeof fetch | null = null;

/** Route the global fetch of a running `withGuardedImages` to
 *  `fetchPublicImage`. Any other caller gets the fetch that was there. */
function installGuardedFetch(): void {
	if (guardedFetch && globalThis.fetch === guardedFetch) return;
	const plain = globalThis.fetch;
	const guarded = (input: Parameters<typeof fetch>[0], init?: Parameters<typeof fetch>[1]) => {
		const card = rendering.getStore();
		if (!card) return plain(input, init);
		const source = input instanceof Request ? input.url : String(input);
		return rendering.exit(() => fetchPublicImage(source, card));
	};
	guardedFetch = Object.assign(guarded, plain) as typeof fetch;
	globalThis.fetch = guardedFetch;
}

/**
 * Run `render` (Satori) with its image fetches guarded. It fails when the
 * render takes longer than `timeoutMs`. Image requests end a little earlier,
 * and one that starts after that is refused, also from a render that failed.
 */
export function withGuardedImages<T>(
	render: () => Promise<T>,
	timeoutMs = RENDER_TIMEOUT_MS,
): Promise<T> {
	installGuardedFetch();
	const now = Date.now();
	const card = { deadline: now + timeoutMs * (1 - DRAW_SHARE) };
	return withDeadline(rendering.run(card, render), now + timeoutMs, "The card took too long to render");
}

/** `fn` (an app callback that Satori calls) with the app's own fetch. */
export function outsideGuard<A extends unknown[], R>(fn: (...args: A) => R): (...args: A) => R {
	return (...args) => rendering.exit(() => fn(...args));
}

interface ElementLike {
	type?: unknown;
	props?: { children?: unknown };
}

/**
 * The element tree with its function components replaced by what they return,
 * as Satori does before it renders. Doing it first runs the app's code, and
 * the requests it makes, outside the guard.
 */
export async function expandComponents(node: unknown): Promise<unknown> {
	if (node === null || typeof node !== "object") return node;
	if (Array.isArray(node)) return Promise.all(node.map(expandComponents));
	const element = node as ElementLike;
	const component = componentOf(element.type);
	if (component) return expandComponents(await component(element.props));
	if (element.props?.children === undefined) return node;
	const children = await expandComponents(element.props.children);
	return { ...element, props: { ...element.props, children } };
}

function componentOf(type: unknown): ((props: unknown) => unknown) | null {
	if (typeof type === "function") {
		// Satori refuses a class component, with its own message.
		return /^class\s/.test(type.toString()) ? null : (type as (props: unknown) => unknown);
	}
	const ref = type as { $$typeof?: symbol; render?: (props: unknown) => unknown } | null;
	if (ref && ref.$$typeof === Symbol.for("react.forward_ref")) return ref.render ?? null;
	return null;
}
