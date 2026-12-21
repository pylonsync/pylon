import { mutation, query, v } from "@pylonsync/functions";

import type { StripeConfig } from "../types";
import { subscriptionEntity } from "./internal";

/**
 * Plugin-internal queries + mutations. Names are namespaced with a
 * `_pylonStripe` prefix to avoid colliding with app functions. The
 * underscore + `internal: true` makes them ineligible for direct
 * HTTP invocation — they only fire via `ctx.runQuery` /
 * `ctx.runMutation` from the action handler factories.
 *
 * Each one is parameterized over the entity names from `cfg.entities`
 * so apps can rename `StripeSubscription` → `Subscription` or
 * `Org` → `Workspace` without forking the plugin. Entity names that
 * the framework needs as relation targets (`v.id("Org")`) can't be
 * dynamic, so the lookup helpers take the entity name as an arg and
 * use the generic `ctx.db.query(entity, filter)` API.
 */

/** Rows per read when a query reads every subscription of a reference. */
const LIST_PAGE = 100;

/** The event id stored with a subscription row. A state read from Stripe
 *  (`current`) stores null: it belongs to no single event, so every later
 *  event of the same second, a repeat delivery of the event that caused
 *  the read included, conflicts and reads the state from Stripe again. */
function eventIdToStore(
	args: { eventId?: string; current?: boolean },
	stored: string | null,
): string | null {
	if (args.current) return null;
	return args.eventId ?? stored;
}

export function internalHandlers(cfg: StripeConfig): Record<string, unknown> {
	const subEnt = subscriptionEntity(cfg);

	return {
		// Every subscription row of the reference, read in pages by id. The
		// server can return fewer rows than $limit (PYLON_QUERY_MAX_LIMIT),
		// so only an empty page ends the loop.
		_pylonStripeListSubsForReference: query({
			args: { referenceId: v.string() },
			internal: true,
			async handler(ctx, args: { referenceId: string }) {
				const rows: Array<Record<string, unknown>> = [];
				for (let after: string | null = null; ; ) {
					const page = await ctx.db.query(subEnt, {
						referenceId: args.referenceId,
						...(after === null ? {} : { id: { $gt: after } }),
						$order: { id: "asc" },
						$limit: LIST_PAGE,
					});
					if (page.length === 0) return rows;
					rows.push(...page);
					after = String(page[page.length - 1]!.id);
				}
			},
		}),

		// First active subscription for a reference id (used by cancel
		// + restore). "Active" here means status ∈
		// (active, trialing, past_due) — those are the states a
		// customer can still mutate from. Canceled / unpaid require
		// a new checkout.
		_pylonStripeFindActiveSubForReference: query({
			args: { referenceId: v.string() },
			internal: true,
			async handler(ctx, args: { referenceId: string }) {
				const rows = (await ctx.db.query(subEnt, {
					referenceId: args.referenceId,
				})) as Array<{
					id: string;
					stripeSubscriptionId: string;
					status: string;
					cancelAtPeriodEnd?: boolean;
				}>;
				return (
					rows.find((r) =>
						["active", "trialing", "past_due"].includes(r.status),
					) ?? null
				);
			},
		}),

		// Read the customer-holder row. Used by resolveCustomerForReference
		// to look up the existing stripeCustomerId + carry email/name
		// through to customer creation.
		_pylonStripeGetCustomerHolder: query({
			args: { entity: v.string(), id: v.string() },
			internal: true,
			async handler(ctx, args: { entity: string; id: string }) {
				return ctx.db.get(args.entity, args.id);
			},
		}),

		// Reverse lookup: customer-id → reference row. Used by the
		// webhook handler to map Stripe events back to our reference.
		_pylonStripeFindByCustomerId: query({
			args: {
				entity: v.string(),
				stripeCustomerId: v.string(),
			},
			internal: true,
			async handler(
				ctx,
				args: { entity: string; stripeCustomerId: string },
			) {
				const rows = (await ctx.db.query(args.entity, {
					stripeCustomerId: args.stripeCustomerId,
				})) as Array<{ id: string }>;
				return rows[0] ?? null;
			},
		}),

		// Org membership check for the default `authorizeReference`.
		// Apps with non-default OrgMember entity names pass their own
		// authorizer instead.
		_pylonStripeOrgMembership: query({
			args: { orgId: v.string(), userId: v.string() },
			internal: true,
			async handler(ctx, args: { orgId: string; userId: string }) {
				return ctx.db.query("OrgMember", {
					orgId: args.orgId,
					userId: args.userId,
				});
			},
		}),

		// Persist a freshly-minted Stripe customer id on the holder row.
		_pylonStripeSetCustomerId: mutation({
			args: {
				entity: v.string(),
				id: v.string(),
				stripeCustomerId: v.string(),
			},
			internal: true,
			async handler(
				ctx,
				args: { entity: string; id: string; stripeCustomerId: string },
			) {
				await ctx.db.update(args.entity, args.id, {
					stripeCustomerId: args.stripeCustomerId,
				});
			},
		}),

		// Upsert the subscription row from a webhook event. Looks up
		// by stripeSubscriptionId (unique) and updates in place when
		// it exists; otherwise inserts. A repeat delivery gives the same
		// end state. Stripe does not deliver events in order, so the row
		// is left as is, and `applied` is false, when:
		//   - the row is canceled and the event is not. Stripe never
		//     reactivates a canceled subscription.
		//   - the event is older than the last event stored on the row.
		//   - the event has the same `created` second as the stored event
		//     but another event id. `conflict` is then true, and the
		//     webhook reads the subscription from Stripe and sends that
		//     state with `current: true`.
		// The mutation locks the subscription id before it reads the row,
		// so two deliveries for one subscription do not interleave.
		_pylonStripeUpsertSubscription: mutation({
			args: {
				referenceId: v.string(),
				stripeCustomerId: v.string(),
				stripeSubscriptionId: v.string(),
				plan: v.string(),
				status: v.string(),
				seats: v.optional(v.number()),
				// Null when the price bills on another period.
				annual: v.optional(v.union(v.boolean(), v.null())),
				// The Stripe event's `created` time, in Unix seconds.
				eventCreated: v.optional(v.number()),
				eventId: v.optional(v.string()),
				// True when the state was read from Stripe after the event.
				current: v.optional(v.boolean()),
				// The webhook sends null when Stripe has no value.
				currentPeriodEnd: v.optional(v.union(v.string(), v.null())),
				cancelAtPeriodEnd: v.optional(v.boolean()),
				canceledAt: v.optional(v.union(v.string(), v.null())),
				trialEnd: v.optional(v.union(v.string(), v.null())),
				limits: v.optional(v.union(v.string(), v.null())),
				createdAt: v.string(),
				updatedAt: v.string(),
			},
			internal: true,
			async handler(
				ctx,
				args: {
					referenceId: string;
					stripeCustomerId: string;
					stripeSubscriptionId: string;
					plan: string;
					status: string;
					seats?: number;
					annual?: boolean | null;
					eventCreated?: number;
					eventId?: string;
					current?: boolean;
					currentPeriodEnd?: string | null;
					cancelAtPeriodEnd?: boolean;
					canceledAt?: string | null;
					trialEnd?: string | null;
					limits?: string | null;
					createdAt: string;
					updatedAt: string;
				},
			) {
				await ctx.db.advisoryLock(`stripe-subscription:${args.stripeSubscriptionId}`);
				const existing = (await ctx.db.query(subEnt, {
					stripeSubscriptionId: args.stripeSubscriptionId,
				})) as Array<{
					id: string;
					status?: string;
					stripeEventCreated?: number | null;
					stripeEventId?: string | null;
				}>;
				const row = existing[0];
				if (row) {
					if (row.status === "canceled" && args.status !== "canceled") {
						return { applied: false, conflict: false };
					}
					if (
						args.eventCreated !== undefined &&
						typeof row.stripeEventCreated === "number"
					) {
						if (args.eventCreated < row.stripeEventCreated) {
							return { applied: false, conflict: false };
						}
						if (
							args.eventCreated === row.stripeEventCreated &&
							!args.current &&
							args.eventId !== undefined &&
							row.stripeEventId !== args.eventId
						) {
							return { applied: false, conflict: true };
						}
					}
					await ctx.db.update(subEnt, row.id, {
						plan: args.plan,
						status: args.status,
						seats: args.seats ?? 1,
						annual: args.annual ?? null,
						stripeEventCreated: args.eventCreated ?? row.stripeEventCreated ?? null,
						stripeEventId: eventIdToStore(args, row.stripeEventId ?? null),
						currentPeriodEnd: args.currentPeriodEnd ?? null,
						cancelAtPeriodEnd: args.cancelAtPeriodEnd ?? false,
						canceledAt: args.canceledAt ?? null,
						trialEnd: args.trialEnd ?? null,
						limits: args.limits ?? null,
						updatedAt: args.updatedAt,
					});
				} else {
					await ctx.db.insert(subEnt, {
						referenceId: args.referenceId,
						stripeCustomerId: args.stripeCustomerId,
						stripeSubscriptionId: args.stripeSubscriptionId,
						plan: args.plan,
						status: args.status,
						seats: args.seats ?? 1,
						annual: args.annual ?? null,
						stripeEventCreated: args.eventCreated ?? null,
						stripeEventId: eventIdToStore(args, null),
						currentPeriodEnd: args.currentPeriodEnd ?? null,
						cancelAtPeriodEnd: args.cancelAtPeriodEnd ?? false,
						canceledAt: args.canceledAt ?? null,
						trialEnd: args.trialEnd ?? null,
						limits: args.limits ?? null,
						createdAt: args.createdAt,
						updatedAt: args.updatedAt,
					});
				}
				return { applied: true, conflict: false };
			},
		}),
	};
}
