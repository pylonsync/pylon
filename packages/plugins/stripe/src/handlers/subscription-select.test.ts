import { afterEach, expect, test } from "bun:test";

import { validateArgs } from "@pylonsync/functions";

import type { StripeConfig } from "../types";
import { cancelSubscriptionHandler } from "./cancel";
import type { SubscriptionRow } from "./internal";
import { createBillingPortalSessionHandler } from "./portal";
import { restoreSubscriptionHandler } from "./restore";

// A reference can have two subscriptions (two first Checkouts at the same
// time make two customers). cancel and restore act only on the subscription
// the call names; the portal opens for that subscription's customer.

const cfg = { referenceType: "org", plans: [] } as unknown as StripeConfig;

type Handler = { handler: (ctx: unknown, args: Record<string, unknown>) => Promise<unknown> };
type ValidatedHandler = { args: Parameters<typeof validateArgs>[1] };

function setup(rows: SubscriptionRow[]) {
	const calls: Array<{ method: string; path: string; body: string }> = [];
	globalThis.fetch = (async (input: string | URL, init?: RequestInit) => {
		const url = new URL(String(input));
		calls.push({ method: init?.method ?? "GET", path: url.pathname, body: String(init?.body ?? "") });
		return new Response(JSON.stringify({ id: "bps_1", url: "https://billing.stripe.test/s" }), { status: 200 });
	}) as typeof fetch;
	const ctx = {
		auth: { userId: "u1", tenantId: "o1" },
		env: { STRIPE_SECRET_KEY: "sk_test_x", PYLON_PUBLIC_URL: "https://app.test" },
		error: (code: string, message: string) => Object.assign(new Error(`${code}: ${message}`), { code }),
		async runQuery(name: string, args: Record<string, unknown>) {
			if (name === "_pylonStripeOrgMembership") return [{ role: "owner" }];
			if (name === "_pylonStripeListSubsForReference") return rows.filter((r) => r.referenceId === args.referenceId);
			if (name === "_pylonStripeGetCustomerHolder") return { id: "o1", stripeCustomerId: "cus_2" };
			throw new Error(`unexpected query ${name}`);
		},
	};
	return { ctx, calls };
}

const rows: SubscriptionRow[] = [
	// Scheduled to cancel; the first row, so the old lookup picked it.
	{ id: "r1", referenceId: "o1", stripeSubscriptionId: "sub_1", stripeCustomerId: "cus_1", status: "active", cancelAtPeriodEnd: true },
	{ id: "r2", referenceId: "o1", stripeSubscriptionId: "sub_2", stripeCustomerId: "cus_2", status: "active", cancelAtPeriodEnd: false },
	{ id: "r3", referenceId: "o2", stripeSubscriptionId: "sub_9", stripeCustomerId: "cus_9", status: "active" },
];

const realFetch = globalThis.fetch;
afterEach(() => {
	globalThis.fetch = realFetch;
});

test("cancel and restore need the subscription id", () => {
	// A call that picks from the current rows can act on another subscription
	// on a retry, so the id is a required argument.
	for (const h of [cancelSubscriptionHandler(cfg), restoreSubscriptionHandler(cfg)] as unknown as ValidatedHandler[]) {
		expect(validateArgs({ referenceId: "o1" }, h.args).errors).not.toEqual([]);
		expect(validateArgs({ referenceId: "o1", subscriptionId: "sub_1" }, h.args).errors).toEqual([]);
	}
});

test("a retry of a cancel acts only on the subscription the first try named", async () => {
	// The first immediate cancel deletes sub_a and its response is lost. The
	// webhook marks sub_a canceled and records sub_b. The retry must not touch sub_b.
	let current: SubscriptionRow[] = [
		{ id: "ra", referenceId: "o1", stripeSubscriptionId: "sub_a", stripeCustomerId: "cus_a", status: "active" },
	];
	const { ctx, calls } = setup([]);
	ctx.runQuery = async (name: string, args: Record<string, unknown>) => {
		if (name === "_pylonStripeOrgMembership") return [{ role: "owner" }];
		if (name === "_pylonStripeListSubsForReference") return current.filter((r) => r.referenceId === args.referenceId);
		throw new Error(`unexpected query ${name}`);
	};
	const cancel = cancelSubscriptionHandler(cfg) as unknown as Handler;
	const args = { referenceId: "o1", subscriptionId: "sub_a", scheduleAtPeriodEnd: false };
	await cancel.handler(ctx, args);
	current = [
		{ ...current[0]!, status: "canceled" },
		{ id: "rb", referenceId: "o1", stripeSubscriptionId: "sub_b", stripeCustomerId: "cus_b", status: "active" },
	];
	expect(await cancel.handler(ctx, args)).toEqual({ scheduled: false });
	expect(calls.map((c) => `${c.method} ${c.path}`)).toEqual(["DELETE /v1/subscriptions/sub_a"]);
});

test("invariant: cancel and restore send requests only for the subscription the call names", async () => {
	// Every mix of row states and call arguments: each Stripe request names
	// args.subscriptionId, and a call without an id is refused by the validator.
	const statuses = ["active", "trialing", "past_due", "canceled", "incomplete"];
	const ids = ["sub_1", "sub_2", "sub_9", "sub_none"];
	for (const s1 of statuses) for (const s2 of statuses) for (const atEnd of [true, false]) {
		const state: SubscriptionRow[] = [
			{ id: "r1", referenceId: "o1", stripeSubscriptionId: "sub_1", stripeCustomerId: "cus_1", status: s1, cancelAtPeriodEnd: atEnd },
			{ id: "r2", referenceId: "o1", stripeSubscriptionId: "sub_2", stripeCustomerId: "cus_2", status: s2, cancelAtPeriodEnd: !atEnd },
			{ id: "r9", referenceId: "o2", stripeSubscriptionId: "sub_9", stripeCustomerId: "cus_9", status: "active" },
		];
		for (const id of ids) for (const immediate of [true, false]) {
			const { ctx, calls } = setup(state);
			const cancel = cancelSubscriptionHandler(cfg) as unknown as Handler;
			const restore = restoreSubscriptionHandler(cfg) as unknown as Handler;
			await cancel.handler(ctx, { referenceId: "o1", subscriptionId: id, scheduleAtPeriodEnd: !immediate }).catch(() => {});
			await restore.handler(ctx, { referenceId: "o1", subscriptionId: id }).catch(() => {});
			for (const c of calls) expect(c.path).toBe(`/v1/subscriptions/${id}`);
			if (id === "sub_9" || id === "sub_none") expect(calls).toEqual([]);
		}
	}
});

test("cancel and restore act on the subscription the id names", async () => {
	const { ctx, calls } = setup(rows);
	await (restoreSubscriptionHandler(cfg) as unknown as Handler).handler(ctx, { referenceId: "o1", subscriptionId: "sub_1" });
	await (cancelSubscriptionHandler(cfg) as unknown as Handler).handler(ctx, { referenceId: "o1", subscriptionId: "sub_2" });
	expect(calls.map((c) => `${c.method} ${c.path} ${c.body}`)).toEqual([
		"POST /v1/subscriptions/sub_1 cancel_at_period_end=false",
		"POST /v1/subscriptions/sub_2 cancel_at_period_end=true",
	]);
});

test("an id of another reference's subscription is NOT_FOUND", async () => {
	const { ctx, calls } = setup(rows);
	const cancel = cancelSubscriptionHandler(cfg) as unknown as Handler;
	await expect(cancel.handler(ctx, { referenceId: "o1", subscriptionId: "sub_9" })).rejects.toThrow("NOT_FOUND");
	const portal = createBillingPortalSessionHandler(cfg) as unknown as Handler;
	await expect(
		portal.handler(ctx, { referenceId: "o1", subscriptionId: "sub_9", returnUrl: "https://app.test/billing" }),
	).rejects.toThrow("NOT_FOUND");
	expect(calls).toEqual([]);
});

test("the portal opens for the customer of the subscription the id names", async () => {
	const { ctx, calls } = setup(rows);
	const portal = createBillingPortalSessionHandler(cfg) as unknown as Handler;
	await portal.handler(ctx, { referenceId: "o1", subscriptionId: "sub_1", returnUrl: "https://app.test/billing" });
	await portal.handler(ctx, { referenceId: "o1", returnUrl: "https://app.test/billing" });
	expect(calls.map((c) => new URLSearchParams(c.body).get("customer"))).toEqual(["cus_1", "cus_2"]);
});
