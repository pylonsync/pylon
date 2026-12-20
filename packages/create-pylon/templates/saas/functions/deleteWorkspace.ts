import { action, v } from "@pylonsync/functions";
import {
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
// subscriptions of every Stripe customer of the workspace from Stripe:
// 1. A subscription that renews blocks the delete. The owner cancels it on
//    the Billing page first.
// 2. The action expires the customers' open Checkout pages, so nobody can
//    pay from one after the delete. If Stripe does not answer, the delete
//    fails. A failed delete leaves every subscription as it was; only the
//    open Checkout pages are gone, and the owner can open a new one.
// 3. _deleteWorkspaceData deletes the rows in one transaction. It fails with
//    BILLING_CHANGED if the workspace got a customer that step 1 did not
//    read. When the workspace has a Stripe customer, it also adds a
//    WorkspaceCleanup job that is due at once.
// 4. The cleanupDeletedWorkspaces cron (every minute) runs the job, also
//    after a restart: it expires the open Checkout pages again, and cancels
//    each subscription that has not ended. For each subscription created
//    after this action started (a Checkout page that finished during the
//    delete), it voids the unpaid invoices and refunds the paid ones. The
//    job checks again for an hour, and after that until each payment and
//    refund of those subscriptions has ended. This action does not call Stripe
//    after the commit, so a slow Stripe answer cannot make a finished delete
//    time out.
export default action<{ orgId: string }, Result>({
  args: { orgId: v.string() },
  async handler(ctx, args) {
    await ctx.requireMember(args.orgId, { role: ["owner"] });
    const { stripeCustomerIds } = await ctx.runQuery<{ stripeCustomerIds: string[] }>(
      "_workspaceBilling",
      { orgId: args.orgId },
    );
    const secretKey = ctx.env.STRIPE_SECRET_KEY;
    const call: StripeCall | null = secretKey ? stripeCaller(secretKey) : null;

    const checkedAt = new Date().toISOString();
    if (call) {
      for (const customerId of stripeCustomerIds) {
        if ((await listSubscriptions(call, customerId)).some(renews)) {
          throw ctx.error("SUBSCRIPTION_ACTIVE", "Cancel the subscription on the Billing page first.");
        }
      }
      for (const customerId of stripeCustomerIds) {
        try {
          await expireOpenCheckouts(call, customerId);
        } catch (err) {
          console.error(`deleteWorkspace: expiring the Checkout pages of customer ${customerId} failed`, err);
          throw ctx.error("STRIPE_UNAVAILABLE", "Stripe did not close the open Checkout pages. Try again.");
        }
      }
    }

    const deleted = await ctx.runMutation<Result & { cleanupId: string | null }>(
      "_deleteWorkspaceData",
      // Without the Stripe key, the cleanup job still refunds from checkedAt,
      // the time before the delete.
      call
        ? { orgId: args.orgId, checkedCustomerIds: stripeCustomerIds, checkedAt }
        : { orgId: args.orgId, checkedAt },
    );
    return { ok: deleted.ok, projects: deleted.projects, tasks: deleted.tasks };
  },
});
