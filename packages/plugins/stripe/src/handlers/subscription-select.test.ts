import { afterEach, expect, test } from "bun:test";

import type { StripeConfig } from "../types";
import { cancelSubscriptionHandler } from "./cancel";
import type { SubscriptionRow } from "./internal";
import { createBillingPortalSessionHandler } from "./portal";
import { restoreSubscriptionHandler } from "./restore";

// A reference can have two subscriptions (two first Checkouts at the same
// time make two customers). cancel, restore and the portal act on the
// subscription the id names; without an id, the reference must have only one.

const cfg = { referenceType: "org", plans: [] } as unknown as StripeConfig;

type Handler = { handler: (ctx: unknown, args: Record<string, unknown>) => Promise<unknown> };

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

test("cancel and restore without an id fail when the reference has two subscriptions", async () => {
	// A retry after a lost response must not act on another subscription.
	const { ctx, calls } = setup(rows);
	const cancel = cancelSubscriptionHandler(cfg) as unknown as Handler;
	const restore = restoreSubscriptionHandler(cfg) as unknown as Handler;
	await expect(cancel.handler(ctx, { referenceId: "o1" })).rejects.toThrow("SUBSCRIPTION_REQUIRED");
	await expect(restore.handler(ctx, { referenceId: "o1" })).rejects.toThrow("SUBSCRIPTION_REQUIRED");
	expect(calls).toEqual([]);
});

test("cancel without an id cancels the reference's only subscription", async () => {
	const { ctx, calls } = setup([rows[1]!, { ...rows[0]!, status: "canceled" }]);
	await (cancelSubscriptionHandler(cfg) as unknown as Handler).handler(ctx, { referenceId: "o1" });
	expect(calls.map((c) => `${c.method} ${c.path}`)).toEqual(["POST /v1/subscriptions/sub_2"]);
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
