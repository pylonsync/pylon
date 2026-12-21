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
			return { applied: true, conflict: false };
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
			return { applied: true, conflict: false };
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
	const twelveMonths = await deliverEvent(
		{ type: "customer.subscription.updated", object: subscriptionObject("cus_1", "active", { id: "price_x", lookup_key: "pro", recurring: { interval: "month", interval_count: 12 } }) },
		{ holders: [{ id: "o1", stripeCustomerId: "cus_1" }], subs: [] },
	);
	expect([yearly, monthly, noRecurring, twelveMonths].map((d) => [d.upserts[0]?.plan, d.upserts[0]?.annual])).toEqual([
		["pro", true],
		["pro", false],
		["pro", true],
		["pro", true],
	]);
});

test("a price that bills on another period is neither yearly nor monthly", async () => {
	const periods = [
		{ interval: "year", interval_count: 2 },
		{ interval: "year", interval_count: 3 },
		{ interval: "month", interval_count: 3 },
		{ interval: "week", interval_count: 1 },
		{ interval: "day", interval_count: 1 },
	];
	const annual: unknown[] = [];
	for (const recurring of periods) {
		const { upserts } = await deliverEvent(
			{ type: "customer.subscription.updated", object: subscriptionObject("cus_1", "active", { id: "price_year", lookup_key: "pro", recurring }) },
			{ holders: [{ id: "o1", stripeCustomerId: "cus_1" }], subs: [] },
		);
		annual.push(upserts[0]?.annual);
	}
	expect(annual).toEqual([null, null, null, null, null]);
});

test("the invoice hook runs as a method of the hooks object", async () => {
	class InvoiceHooks {
		invoices: string[] = [];
		onInvoice(_ctx: unknown, e: { invoice: { id: string } }) {
			this.invoices.push(e.invoice.id);
		}
	}
	const hooks = new InvoiceHooks();
	await deliverEvent(
		{ type: "invoice.paid", object: { id: "in_1", status: "paid", amount_due: 100, period_start: 0, period_end: 0, customer: "cus_1" } },
		{ holders: [{ id: "o1", stripeCustomerId: "cus_1" }], subs: [] },
		hooks as unknown as Record<string, (...a: unknown[]) => unknown>,
	);
	expect(hooks.invoices).toEqual(["in_1"]);
});

/**
 * Delivers signed subscription events, in order, to a webhook whose upserts
 * run the plugin's upsert mutation against one stored table.
 */
async function deliverInOrder(
	events: Array<{ type: string; created: number; status: string; id?: string }>,
	stripeStatus?: string,
) {
	const secret = "whsec_test";
	const plans = [{ name: "pro", priceId: "price_month" }];
	const fired: string[] = [];
	const hooks = {
		onSubscriptionActivate: () => void fired.push("activate"),
		onSubscriptionUpdate: () => void fired.push("update"),
		onSubscriptionCancel: () => void fired.push("cancel"),
	};
	const webhookCfg = { referenceType: "org", plans, hooks, getWebhookSecret: () => secret } as unknown as StripeConfig;
	const upsert = internalHandlers(webhookCfg)._pylonStripeUpsertSubscription as unknown as Handler;
	const rows: Array<Record<string, unknown>> = [];
	const dbCalls: string[] = [];
	const db = {
		async advisoryLock(key: string) {
			dbCalls.push(`lock ${key}`);
		},
		async query(_entity: string, filter: Record<string, unknown>) {
			dbCalls.push("query");
			return rows.filter((r) => Object.entries(filter).every(([k, v]) => r[k] === v));
		},
		async update(_entity: string, id: string, patch: Record<string, unknown>) {
			Object.assign(rows.find((r) => r.id === id)!, patch);
		},
		async insert(_entity: string, row: Record<string, unknown>) {
			rows.push({ id: `row_${rows.length + 1}`, ...row });
		},
	};
	const fetched: string[] = [];
	globalThis.fetch = (async (url: string) => {
		fetched.push(String(url));
		if (stripeStatus === undefined) throw new Error(`unexpected fetch ${url}`);
		return new Response(JSON.stringify(subscriptionObject("cus_1", stripeStatus, { id: "price_month" })));
	}) as unknown as typeof fetch;
	for (const e of events) {
		const body = JSON.stringify({
			id: e.id ?? `evt_${e.created}`,
			type: e.type,
			created: e.created,
			data: { object: subscriptionObject("cus_1", e.status, { id: "price_month" }) },
		});
		const ctx = {
			env: { STRIPE_SECRET_KEY: "sk_test_x" },
			request: { headers: { "stripe-signature": await signed(secret, body) }, rawBody: body },
			error: (code: string, message: string) => new Error(`${code}: ${message}`),
			async runQuery(name: string, args: Record<string, string>) {
				if (name === "_pylonStripeFindByCustomerId" && args.entity === "Org") return { id: "o1" };
				throw new Error(`unexpected query ${name}`);
			},
			runMutation: (_name: string, args: Record<string, unknown>) => upsert.handler({ db }, args),
		};
		await (stripeWebhookHandler(webhookCfg) as unknown as Handler).handler(ctx, {});
	}
	return { rows, fired, dbCalls, fetched };
}

test("a delayed update after the cancel event keeps the subscription canceled", async () => {
	// Stripe sends the update (created at 200) after the delete (created at 300).
	const { rows, fired } = await deliverInOrder([
		{ type: "customer.subscription.created", created: 100, status: "active" },
		{ type: "customer.subscription.deleted", created: 300, status: "canceled" },
		{ type: "customer.subscription.updated", created: 200, status: "active" },
	]);
	expect(rows.map((r) => [r.status, r.stripeEventCreated])).toEqual([["canceled", 300]]);
	expect(fired).toEqual(["activate", "cancel"]);
});

test("a canceled subscription stays canceled for a later event of another status", async () => {
	const { rows, fired } = await deliverInOrder([
		{ type: "customer.subscription.created", created: 100, status: "active" },
		{ type: "customer.subscription.deleted", created: 200, status: "canceled" },
		{ type: "customer.subscription.updated", created: 300, status: "active" },
	]);
	expect(rows.map((r) => r.status)).toEqual(["canceled"]);
	expect(fired).toEqual(["activate", "cancel"]);
});

test("an update older than the stored event changes nothing", async () => {
	const { rows, fired } = await deliverInOrder([
		{ type: "customer.subscription.created", created: 100, status: "trialing" },
		{ type: "customer.subscription.updated", created: 300, status: "past_due" },
		{ type: "customer.subscription.updated", created: 200, status: "active" },
		{ type: "customer.subscription.updated", created: 300, status: "past_due" },
	]);
	expect(rows.map((r) => [r.status, r.stripeEventCreated])).toEqual([["past_due", 300]]);
	// The repeat delivery of the event at 300 runs its hook again.
	expect(fired).toEqual(["activate", "update", "update"]);
});

test("the upsert locks the subscription id before it reads the row", async () => {
	const { dbCalls } = await deliverInOrder([
		{ type: "customer.subscription.created", created: 100, status: "active" },
	]);
	expect(dbCalls[0]).toMatch(/^lock stripe-subscription:/);
	expect(dbCalls[1]).toBe("query");
});

test("a second event in the same second stores the state read from Stripe", async () => {
	// The update to active arrives before the create event of the same second.
	const { rows, fired, fetched } = await deliverInOrder(
		[
			{ type: "customer.subscription.updated", created: 100, status: "active", id: "evt_b" },
			{ type: "customer.subscription.created", created: 100, status: "incomplete", id: "evt_a" },
		],
		"active",
	);
	expect(rows.map((r) => [r.status, r.stripeEventId])).toEqual([["active", null]]);
	expect(fetched).toHaveLength(1);
	expect(fetched[0]).toContain("/subscriptions/");
	expect(fired).toEqual(["update", "activate"]);
});

test("a repeat delivery of the event whose state was read from Stripe keeps that state", async () => {
	const { rows, fetched } = await deliverInOrder(
		[
			{ type: "customer.subscription.updated", created: 100, status: "active", id: "evt_b" },
			{ type: "customer.subscription.created", created: 100, status: "incomplete", id: "evt_a" },
			{ type: "customer.subscription.created", created: 100, status: "incomplete", id: "evt_a" },
		],
		"active",
	);
	expect(rows.map((r) => r.status)).toEqual(["active"]);
	// The repeat delivery reads the state from Stripe again.
	expect(fetched).toHaveLength(2);
});
