import { afterEach, expect, test } from "bun:test";

import { validateArgs } from "@pylonsync/functions";

import { buildStripeManifest } from "../manifest";
import type { StripeConfig } from "../types";
import { cancelSubscriptionHandler } from "./cancel";
import { createBillingPortalSessionHandler } from "./portal";
import { internalHandlers } from "./queries";
import { restoreSubscriptionHandler } from "./restore";
import { stripeWebhookHandler } from "./webhook";

const cfg = { referenceType: "org", plans: [] } as unknown as StripeConfig;

type Query = { handler: (ctx: unknown, args: Record<string, unknown>) => Promise<unknown> };
type Handler = { args: Record<string, unknown>; handler: (ctx: unknown, args: Record<string, unknown>) => Promise<unknown> };

const realFetch = globalThis.fetch;
afterEach(() => {
	globalThis.fetch = realFetch;
});

/** A db that, like a server with PYLON_QUERY_MAX_LIMIT=1, returns one row per query. */
function cappedDb(rows: Array<Record<string, unknown>>) {
	return {
		async query(_entity: string, filter: Record<string, unknown>) {
			const after = (filter.id as { $gt?: string } | undefined)?.$gt;
			return rows
				.filter((r) => r.referenceId === filter.referenceId)
				.filter((r) => after === undefined || String(r.id) > after)
				.sort((a, b) => String(a.id).localeCompare(String(b.id)))
				.slice(0, 1);
		},
	};
}

test("the subscription list of a reference reads past the server's row cap", async () => {
	const list = internalHandlers(cfg)._pylonStripeListSubsForReference as Query;
	const rows = [
		{ id: "r1", referenceId: "o1", stripeSubscriptionId: "sub_1" },
		{ id: "r2", referenceId: "o1", stripeSubscriptionId: "sub_2" },
		{ id: "r3", referenceId: "o2", stripeSubscriptionId: "sub_9" },
	];
	const got = (await list.handler({ db: cappedDb(rows) }, { referenceId: "o1" })) as Array<{ id: string }>;
	expect(got.map((r) => r.id)).toEqual(["r1", "r2"]);
});

test("the manifest declares each argument of cancel, restore and the portal", () => {
	const manifest = buildStripeManifest(cfg);
	const handlers: Record<string, Handler> = {
		cancelSubscription: cancelSubscriptionHandler(cfg) as unknown as Handler,
		restoreSubscription: restoreSubscriptionHandler(cfg) as unknown as Handler,
		createBillingPortalSession: createBillingPortalSessionHandler(cfg) as unknown as Handler,
	};
	for (const [name, handler] of Object.entries(handlers)) {
		const declared = manifest.actions.find((a) => a.name === name) as unknown as {
			input?: Array<{ name: string }>;
		};
		expect([name, (declared.input ?? []).map((i) => i.name).sort()]).toEqual([
			name,
			Object.keys(handler.args).sort(),
		]);
	}
});

async function signed(secret: string, body: string): Promise<string> {
	const ts = Math.floor(Date.now() / 1000);
	const key = await crypto.subtle.importKey(
		"raw",
		new TextEncoder().encode(secret),
		{ name: "HMAC", hash: "SHA-256" },
		false,
		["sign"],
	);
	const mac = await crypto.subtle.sign("HMAC", key, new TextEncoder().encode(`${ts}.${body}`));
	return `t=${ts},v1=${[...new Uint8Array(mac)].map((b) => b.toString(16).padStart(2, "0")).join("")}`;
}

function subscriptionEvent(customer: string): string {
	return JSON.stringify({
		id: "evt_1",
		type: "customer.subscription.created",
		data: {
			object: {
				id: "sub_first",
				customer,
				status: "trialing",
				cancel_at_period_end: false,
				canceled_at: null,
				trial_end: null,
				items: { data: [{ quantity: 1, price: { id: "price_year" } }] },
			},
		},
	});
}

// Two first Checkouts at the same time create two customers, and the Org row
// keeps only the last one. The first customer's events must still reach the org.
async function deliver(customerMetadata: Record<string, string> | null, orgs: string[]) {
	const secret = "whsec_test";
	const plans = [{ name: "pro", priceId: "price_month", annualPriceId: "price_year" }];
	const webhookCfg = { referenceType: "org", plans, getWebhookSecret: () => secret } as unknown as StripeConfig;
	const internals = internalHandlers(webhookCfg) as Record<string, { args: Parameters<typeof validateArgs>[1] }>;
	const fetched: string[] = [];
	globalThis.fetch = (async (input: string | URL) => {
		fetched.push(new URL(String(input)).pathname);
		const body = customerMetadata === null ? { id: "cus_first", deleted: true } : { id: "cus_first", metadata: customerMetadata };
		return new Response(JSON.stringify(body), { status: 200 });
	}) as typeof fetch;
	const body = subscriptionEvent("cus_first");
	const upserts: Record<string, unknown>[] = [];
	const ctx = {
		env: { STRIPE_SECRET_KEY: "sk_test_x" },
		request: { headers: { "stripe-signature": await signed(secret, body) }, rawBody: body },
		error: (code: string, message: string) => new Error(`${code}: ${message}`),
		async runQuery(name: string, args: Record<string, string>) {
			// The Org row holds the second customer only.
			if (name === "_pylonStripeFindByCustomerId") return args.stripeCustomerId === "cus_second" ? { id: "o1" } : null;
			if (name === "_pylonStripeGetCustomerHolder") return orgs.includes(args.id!) ? { id: args.id } : null;
			throw new Error(`unexpected query ${name}`);
		},
		async runMutation(name: string, args: Record<string, unknown>) {
			expect(validateArgs(args, internals[name]!.args).errors).toEqual([]);
			upserts.push(args);
			return null;
		},
	};
	await (stripeWebhookHandler(webhookCfg) as unknown as Handler).handler(ctx, {});
	return { upserts, fetched };
}

test("a subscription event of a customer that the Org row does not hold reaches its org", async () => {
	const { upserts, fetched } = await deliver({ referenceId: "o1", referenceType: "org" }, ["o1"]);
	expect(fetched).toEqual(["/v1/customers/cus_first"]);
	expect(upserts.map((u) => [u.referenceId, u.stripeCustomerId, u.stripeSubscriptionId, u.annual])).toEqual([
		["o1", "cus_first", "sub_first", true],
	]);
});

test("a customer with no plugin metadata, another reference type, a deleted org or a deleted customer is dropped", async () => {
	expect((await deliver({}, ["o1"])).upserts).toEqual([]);
	expect((await deliver({ referenceId: "o1", referenceType: "user" }, ["o1"])).upserts).toEqual([]);
	expect((await deliver({ referenceId: "o1", referenceType: "org" }, [])).upserts).toEqual([]);
	expect((await deliver(null, ["o1"])).upserts).toEqual([]);
});

/** Delivers one signed event to the webhook with a db of holder rows and stored subscription rows. */
async function deliverEvent(
	event: { type: string; object: Record<string, unknown> },
	db: { holders: Array<{ id: string; stripeCustomerId?: string }>; subs: Array<{ referenceId: string; stripeCustomerId: string }> },
	hooks: Record<string, (...a: unknown[]) => unknown> = {},
) {
	const secret = "whsec_test";
	const plans = [{ name: "pro", priceId: "price_month", annualPriceId: "price_year" }];
	const webhookCfg = { referenceType: "org", plans, hooks, getWebhookSecret: () => secret } as unknown as StripeConfig;
	const fetched: string[] = [];
	globalThis.fetch = (async (input: string | URL) => {
		fetched.push(new URL(String(input)).pathname);
		return new Response(JSON.stringify({ id: "cus_x", deleted: true }), { status: 200 });
	}) as typeof fetch;
	const body = JSON.stringify({ id: "evt_1", type: event.type, data: { object: event.object } });
	const upserts: Record<string, unknown>[] = [];
	const ctx = {
		env: { STRIPE_SECRET_KEY: "sk_test_x" },
		request: { headers: { "stripe-signature": await signed(secret, body) }, rawBody: body },
		error: (code: string, message: string) => new Error(`${code}: ${message}`),
		async runQuery(name: string, args: Record<string, string>) {
			if (name === "_pylonStripeFindByCustomerId" && args.entity === "Org") {
				return db.holders.find((h) => h.stripeCustomerId === args.stripeCustomerId) ?? null;
			}
			if (name === "_pylonStripeFindByCustomerId" && args.entity === "StripeSubscription") {
				return db.subs.find((r) => r.stripeCustomerId === args.stripeCustomerId) ?? null;
			}
			if (name === "_pylonStripeGetCustomerHolder") return db.holders.find((h) => h.id === args.id) ?? null;
			throw new Error(`unexpected query ${name} ${JSON.stringify(args)}`);
		},
		async runMutation(_name: string, args: Record<string, unknown>) {
			upserts.push(args);
			return null;
		},
	};
	await (stripeWebhookHandler(webhookCfg) as unknown as Handler).handler(ctx, {});
	return { upserts, fetched };
}

function subscriptionObject(customer: string, status: string, price: Record<string, unknown>) {
	return {
		id: "sub_first",
		customer,
		status,
		cancel_at_period_end: false,
		canceled_at: null,
		trial_end: null,
		items: { data: [{ quantity: 1, price }] },
	};
}

test("a cancel event of a deleted customer reaches the reference of its stored subscription", async () => {
	// Deleting a customer in Stripe cancels its subscriptions, and the deleted
	// customer has no metadata. The stored row still names the org.
	const canceled: unknown[] = [];
	const { upserts, fetched } = await deliverEvent(
		{ type: "customer.subscription.deleted", object: subscriptionObject("cus_first", "canceled", { id: "price_month" }) },
		{ holders: [{ id: "o1", stripeCustomerId: "cus_second" }], subs: [{ referenceId: "o1", stripeCustomerId: "cus_first" }] },
		{ onSubscriptionCancel: (_ctx, e) => canceled.push((e as { referenceId: string }).referenceId) },
	);
	expect(fetched).toEqual([]);
	expect(upserts.map((u) => [u.referenceId, u.stripeSubscriptionId, u.status])).toEqual([["o1", "sub_first", "canceled"]]);
	expect(canceled).toEqual(["o1"]);
});

test("a stored subscription row of a deleted org maps nothing", async () => {
	const { upserts } = await deliverEvent(
		{ type: "customer.subscription.deleted", object: subscriptionObject("cus_first", "canceled", { id: "price_month" }) },
		{ holders: [], subs: [{ referenceId: "o1", stripeCustomerId: "cus_first" }] },
	);
	expect(upserts).toEqual([]);
});

test("an invoice event with no invoice hook sends no Stripe request", async () => {
	const { fetched } = await deliverEvent(
		{ type: "invoice.created", object: { id: "in_1", status: "draft", amount_due: 100, period_start: 0, period_end: 0, customer: "cus_unknown" } },
		{ holders: [], subs: [] },
	);
	expect(fetched).toEqual([]);
});

test("the billing interval comes from the price's recurring interval", async () => {
	// A yearly subscription keeps its old price id after the catalog changes.
	const yearly = await deliverEvent(
		{ type: "customer.subscription.updated", object: subscriptionObject("cus_1", "active", { id: "price_old_year", lookup_key: "pro", recurring: { interval: "year", interval_count: 1 } }) },
		{ holders: [{ id: "o1", stripeCustomerId: "cus_1" }], subs: [] },
	);
	const monthly = await deliverEvent(
		{ type: "customer.subscription.updated", object: subscriptionObject("cus_1", "active", { id: "price_year", recurring: { interval: "month", interval_count: 1 } }) },
		{ holders: [{ id: "o1", stripeCustomerId: "cus_1" }], subs: [] },
	);
	const noRecurring = await deliverEvent(
		{ type: "customer.subscription.updated", object: subscriptionObject("cus_1", "active", { id: "price_year" }) },
		{ holders: [{ id: "o1", stripeCustomerId: "cus_1" }], subs: [] },
	);
	expect([yearly, monthly, noRecurring].map((d) => [d.upserts[0]?.plan, d.upserts[0]?.annual])).toEqual([
		["pro", true],
		["pro", false],
		["pro", true],
	]);
});
