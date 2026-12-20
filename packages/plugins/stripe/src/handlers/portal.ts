import { action, v } from "@pylonsync/functions";

import { stripeRequest } from "../client";
import { assertSafeRedirectUrl } from "../safe-url";
import type { HandlerCtx, StripeConfig } from "../types";
import {
	authorizeReference,
	resolveCustomerForReference,
	resolveSecretKey,
	subscriptionForReference,
} from "./internal";

/**
 * Factory: returns an action handler that opens a Stripe Billing
 * Portal session for the reference. Customer manages their card,
 * downloads invoices, cancels the subscription — all without the
 * app having to build a billing UI.
 *
 * With `subscriptionId` (it must belong to the reference), the portal
 * opens for that subscription's customer. A reference can have more
 * than one customer (two first Checkouts at the same time), and the
 * customer-holder row keeps only the last one.
 *
 * Portal config (return URL allow-list, products, branding) is set
 * once in the Stripe dashboard; this handler just mints sessions.
 */
export function createBillingPortalSessionHandler(cfg: StripeConfig) {
	return action({
		args: {
			referenceId: v.optional(v.string()),
			subscriptionId: v.optional(v.string()),
			returnUrl: v.string(),
		},
		async handler(
			ctx: HandlerCtx,
			args: { referenceId?: string; subscriptionId?: string; returnUrl: string },
		) {
			const referenceId = args.referenceId ?? defaultReferenceId(ctx, cfg);
			if (!referenceId) {
				throw ctx.error(
					"NO_REFERENCE",
					"referenceId required (no active tenant or user)",
				);
			}
			await authorizeReference(ctx, cfg, referenceId, "billingPortal");

			assertSafeRedirectUrl(args.returnUrl, ctx.env.PYLON_PUBLIC_URL, {
				extraOrigins: ctx.env.PYLON_CORS_ORIGIN,
			});

			let customerId: string;
			if (args.subscriptionId !== undefined) {
				const sub = await subscriptionForReference(ctx, referenceId, {
					subscriptionId: args.subscriptionId,
				});
				if (!sub?.stripeCustomerId) {
					throw ctx.error("NOT_FOUND", "no such subscription for reference");
				}
				customerId = sub.stripeCustomerId;
			} else {
				({ customerId } = await resolveCustomerForReference(ctx, cfg, referenceId));
			}

			const secretKey = resolveSecretKey(ctx, cfg);
			const session = await stripeRequest<{ id: string; url: string }>(
				{ secretKey, apiVersion: cfg.apiVersion },
				"POST",
				"/billing_portal/sessions",
				{ customer: customerId, return_url: args.returnUrl },
			);
			return { url: session.url, id: session.id };
		},
	});
}

function defaultReferenceId(
	ctx: HandlerCtx,
	cfg: StripeConfig,
): string | null {
	if (cfg.referenceType === "user") return ctx.auth.userId ?? null;
	if (cfg.referenceType === "org") return ctx.auth.tenantId ?? null;
	return null;
}
