/**
 * Plan resolution helpers — map a Stripe subscription item back to
 * the app's plan name, and the reverse (plan name → price id) for
 * checkout session creation.
 *
 * Stripe sometimes elides `nickname` / `lookup_key` on webhook
 * payloads (the price object is shallow-expanded), which made
 * yapless's old plan-derivation function silently demote orgs to
 * "pending" after a successful checkout. We try three signals in
 * order so the resolver still works when any one is missing:
 *
 *   1. price.lookup_key (operator-set, most stable)
 *   2. price.nickname   (often elided on webhooks)
 *   3. price.id matched against the plan catalog's priceId/annualPriceId
 *
 * `annual` comes from the price's `recurring` interval when Stripe sends
 * it (a yearly subscription keeps its old price id after the catalog
 * changes), else from the catalog's annualPriceId. It is true for one
 * year (or 12 months), false for one month, and null for any other
 * period (for example two years or one week).
 */

import type { StripePlan, StripeSubscription } from "./types";

export function findPlanByName(
	plans: StripePlan[],
	name: string,
): StripePlan | undefined {
	return plans.find((p) => p.name === name);
}

export interface ResolvedPlan {
	plan: StripePlan | null;
	annual: boolean | null;
}

type Recurring = { interval: string; interval_count?: number };

function annualFromRecurring(recurring: Recurring): boolean | null {
	const count = recurring.interval_count ?? 1;
	if (recurring.interval === "year" && count === 1) return true;
	if (recurring.interval === "month" && count === 12) return true;
	if (recurring.interval === "month" && count === 1) return false;
	return null;
}

export function planFromSubscription(
	plans: StripePlan[],
	sub: StripeSubscription,
): ResolvedPlan {
	const item = sub.items.data[0];
	if (!item) return { plan: null, annual: false };
	const priceId = item.price.id;
	const recurring = item.price.recurring;
	const interval = (catalogAnnual: boolean) =>
		recurring ? annualFromRecurring(recurring) : catalogAnnual;
	const key = item.price.lookup_key ?? item.price.nickname ?? undefined;
	if (key) {
		const byKey = plans.find((p) => p.name === key);
		if (byKey) return { plan: byKey, annual: interval(byKey.annualPriceId === priceId) };
	}
	for (const p of plans) {
		if (p.priceId === priceId) return { plan: p, annual: interval(false) };
		if (p.annualPriceId === priceId) return { plan: p, annual: interval(true) };
	}
	return { plan: null, annual: interval(false) };
}

export function periodEndFromSubscription(
	sub: StripeSubscription,
): string | null {
	const ts =
		sub.items.data[0]?.current_period_end ?? sub.current_period_end ?? null;
	if (!ts) return null;
	return new Date(ts * 1000).toISOString();
}
