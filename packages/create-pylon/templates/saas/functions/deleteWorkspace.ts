import { action, v } from "@pylonsync/functions";
import {
  endSubscriptions,
  expireOpenCheckouts,
  listSubscriptions,
  renews,
  stripeCaller,
  type StripeCall,
} from "../lib/workspace-billing";

type Result = { ok: true; projects: number; tasks: number };

// deleteWorkspace: deletes a workspace and everything in it. Owners only.
// The framework's DELETE /api/auth/orgs/:id removes only the Org, its
// memberships and its invites, so the settings page calls this function.
//
// Billing: the subscription rows in the database follow Stripe webhooks, so
// they can be out of date (for example, a restore that the webhook has not
// reported yet). With Stripe configured, this action reads the
// subscriptions from Stripe:
// 1. A subscription that renews blocks the delete. The owner cancels it on
//    the Billing page first.
// 2. Open Checkout pages expire, and each subscription that has not ended
//    is canceled now, so nothing can renew or be restored.
// 3. _deleteWorkspaceData deletes the rows in one transaction.
// 4. Stripe is read again, and a subscription that a Checkout started
//    during the delete is canceled. A failure here is logged, because the
//    workspace is already deleted.
export default action<{ orgId: string }, Result>({
  args: { orgId: v.string() },
  async handler(ctx, args) {
    await ctx.requireMember(args.orgId, { role: ["owner"] });
    const { stripeCustomerId } = await ctx.runQuery<{ stripeCustomerId: string | null }>(
      "_workspaceBilling",
      { orgId: args.orgId },
    );
    const secretKey = ctx.env.STRIPE_SECRET_KEY;
    const call: StripeCall | null = secretKey && stripeCustomerId ? stripeCaller(secretKey) : null;

    if (call && stripeCustomerId) {
      const subs = await listSubscriptions(call, stripeCustomerId);
      if (subs.some(renews)) {
        throw ctx.error("SUBSCRIPTION_ACTIVE", "Cancel the subscription on the Billing page first.");
      }
      await expireOpenCheckouts(call, stripeCustomerId);
      await endSubscriptions(call, subs);
    }

    const result = await ctx.runMutation<Result>("_deleteWorkspaceData", {
      orgId: args.orgId,
      stripeChecked: call !== null,
    });

    if (call && stripeCustomerId) {
      try {
        await endSubscriptions(call, await listSubscriptions(call, stripeCustomerId));
      } catch (err) {
        // The workspace is already deleted, so the caller gets a success.
        // The operator checks the customer in the Stripe dashboard.
        console.error(
          `deleteWorkspace: workspace ${args.orgId} is deleted, but the Stripe check of customer ${stripeCustomerId} failed`,
          err,
        );
      }
    }
    return result;
  },
});
