import { action } from "@pylonsync/functions";

import { stripeRequest } from "../client";
import { periodEndFromSubscription, planFromSubscription } from "../plans";
import { verifyStripeSignature } from "../signature";
import type {
	HandlerCtx,
	StripeConfig,
	StripeEvent,
	StripeInvoice,
	StripeSubscription,
} from "../types";
import {
	resolveSecretKey,
	resolveWebhookSecret,
	subscriptionEntity,
} from "./internal";

/**
 * Factory: returns the unified webhook handler. Verifies signature,
 * routes by event type, upserts the canonical Subscription row,
 * fires lifecycle hooks.
 *
 * Event coverage (matches the better-auth Stripe plugin):
 *
 *   customer.subscription.created   → upsert row, status=active|trialing
 *   customer.subscription.updated   → upsert row, reflect new plan/seats/period
 *   customer.subscription.deleted   → row → status=canceled
 *   customer.subscription.trial_will_end → onEvent hook only
 *   invoice.created/finalized/paid/payment_failed/voided → onInvoice hook
 *   anything else                   → cfg.hooks.onEvent
 *
 * Mounted at `POST /api/webhooks/stripeWebhook` by Pylon's webhook
 * router. Configure your Stripe dashboard endpoint with that URL
 * and the signing secret as `STRIPE_WEBHOOK_SECRET`.
 */
export function stripeWebhookHandler(cfg: StripeConfig) {
	return action({
		// Webhook receivers are unauthenticated by nature: Stripe POSTs
		// anonymously, so the default `auth: "user"` 401s every delivery
		// before the handler runs. The real auth boundary is the signature
		// check below (verifyStripeSignature against STRIPE_WEBHOOK_SECRET),
		// not a user session.
		auth: "public",
		args: {},
		async handler(ctx: HandlerCtx) {
			if (!ctx.request) {
				throw ctx.error(
					"BAD_INVOCATION",
					"stripeWebhook requires HTTP request context",
				);
			}
			const secret = resolveWebhookSecret(ctx, cfg);
			const sigHeader = ctx.request.headers["stripe-signature"];
			const ok = await verifyStripeSignature(
				secret,
				ctx.request.rawBody,
				sigHeader,
			);
			if (ok !== true) {
				throw ctx.error("INVALID_SIGNATURE", `stripe sig: ${ok}`);
			}

			let event: StripeEvent;
			try {
				event = JSON.parse(ctx.request.rawBody) as StripeEvent;
			} catch {
				throw ctx.error("BAD_BODY", "invalid JSON");
			}

			switch (event.type) {
				case "customer.subscription.created":
				case "customer.subscription.updated":
				case "customer.subscription.deleted": {
					const sub = event.data.object as unknown as StripeSubscription;
					await handleSubscriptionEvent(ctx, cfg, event, sub);
					return { ok: true, type: event.type };
				}
				case "invoice.created":
				case "invoice.finalized":
				case "invoice.paid":
				case "invoice.payment_failed":
				case "invoice.voided": {
					const inv = event.data.object as unknown as StripeInvoice;
					await handleInvoiceEvent(ctx, cfg, event, inv);
					return { ok: true, type: event.type };
				}
				default:
					if (cfg.hooks?.onEvent) await cfg.hooks.onEvent(ctx, event);
					return { ignored: event.type };
			}
		},
	});
}

async function handleSubscriptionEvent(
	ctx: HandlerCtx,
	cfg: StripeConfig,
	event: StripeEvent,
	sub: StripeSubscription,
): Promise<void> {
	const referenceId = await referenceFromCustomerId(ctx, cfg, sub.customer);
	if (!referenceId) {
		// No mapping — log + drop. The app likely deleted the
		// reference; Stripe will retry the webhook for a while and
		// eventually mark it as failed.
		return;
	}
	const { plan, annual } = planFromSubscription(cfg.plans, sub);
	const planName = plan?.name ?? "pending";
	const now = new Date().toISOString();
	await ctx.runMutation("_pylonStripeUpsertSubscription", {
		referenceId,
		stripeCustomerId: sub.customer,
		stripeSubscriptionId: sub.id,
		plan: planName,
		status: sub.status,
		seats: sub.items.data[0]?.quantity ?? 1,
		annual,
		currentPeriodEnd: periodEndFromSubscription(sub),
		cancelAtPeriodEnd: !!sub.cancel_at_period_end,
		canceledAt: sub.canceled_at
			? new Date(sub.canceled_at * 1000).toISOString()
			: null,
		trialEnd: sub.trial_end ? new Date(sub.trial_end * 1000).toISOString() : null,
		limits: plan?.limits ? JSON.stringify(plan.limits) : null,
		createdAt: now,
		updatedAt: now,
	});
	if (event.type === "customer.subscription.created" && cfg.hooks?.onSubscriptionActivate) {
		await cfg.hooks.onSubscriptionActivate(ctx, { referenceId, plan: planName, subscription: sub });
	} else if (event.type === "customer.subscription.updated" && cfg.hooks?.onSubscriptionUpdate) {
		await cfg.hooks.onSubscriptionUpdate(ctx, { referenceId, plan: planName, subscription: sub });
	} else if (event.type === "customer.subscription.deleted" && cfg.hooks?.onSubscriptionCancel) {
		await cfg.hooks.onSubscriptionCancel(ctx, { referenceId, subscription: sub });
	}
}

async function handleInvoiceEvent(
	ctx: HandlerCtx,
	cfg: StripeConfig,
	event: StripeEvent,
	inv: StripeInvoice,
): Promise<void> {
	const onInvoice = cfg.hooks?.onInvoice;
	if (!onInvoice) return;
	const referenceId = await referenceFromCustomerId(ctx, cfg, inv.customer);
	if (!referenceId) return;
	await onInvoice(ctx, { referenceId, eventType: event.type, invoice: inv });
}

/**
 * The reference of a Stripe customer. Invariant: an event is stored under
 * a reference only when its holder row exists and the reference owns the
 * customer. In order:
 *
 *   1. The customer-holder row with that customer id.
 *   2. A stored subscription row of that customer. A customer belongs to
 *      one reference, and the row was stored under it. This also maps a
 *      customer deleted in Stripe, which keeps no metadata.
 *   3. The customer read from Stripe. The holder row keeps only the last
 *      customer of a reference (two first Checkouts at the same time make
 *      two customers); the plugin creates each customer with
 *      `metadata.referenceId` and `metadata.referenceType`. That reference
 *      is used when its type is `cfg.referenceType`.
 *
 * 2 and 3 use the reference only when its holder row exists.
 */
async function referenceFromCustomerId(
	ctx: HandlerCtx,
	cfg: StripeConfig,
	customerId: string,
): Promise<string | null> {
	const holder = cfg.entities?.customerHolder ??
		(cfg.referenceType === "user" ? "User" : "Org");
	const row = await ctx.runQuery<{ id: string } | null>(
		"_pylonStripeFindByCustomerId",
		{ entity: holder, stripeCustomerId: customerId },
	);
	if (row) return row.id;

	const holderExists = async (id: string) =>
		(await ctx.runQuery<{ id: string } | null>("_pylonStripeGetCustomerHolder", {
			entity: holder,
			id,
		})) !== null;

	const stored = await ctx.runQuery<{ referenceId?: string } | null>(
		"_pylonStripeFindByCustomerId",
		{ entity: subscriptionEntity(cfg), stripeCustomerId: customerId },
	);
	if (stored?.referenceId) {
		return (await holderExists(stored.referenceId)) ? stored.referenceId : null;
	}

	const customer = await stripeRequest<{
		deleted?: boolean;
		metadata?: Record<string, string>;
	}>(
		{ secretKey: resolveSecretKey(ctx, cfg), apiVersion: cfg.apiVersion },
		"GET",
		`/customers/${encodeURIComponent(customerId)}`,
	);
	const referenceId = customer.metadata?.referenceId;
	if (customer.deleted || !referenceId) return null;
	if (customer.metadata?.referenceType !== cfg.referenceType) return null;
	return (await holderExists(referenceId)) ? referenceId : null;
}
