import { action, v } from "@pylonsync/functions";
import { listSubscriptions, renews, stripeCaller, type StripeCall } from "../lib/workspace-billing";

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
//    the Billing page first. Nothing in Stripe changes before step 2
//    commits, so a failed delete leaves the paid period as it was.
// 2. _deleteWorkspaceData deletes the rows in one transaction. It fails with
//    BILLING_CHANGED if the workspace got a customer that step 1 did not
//    read. When the workspace has a Stripe customer, it also adds a
//    WorkspaceCleanup job that is due at once.
// 3. The cleanupDeletedWorkspaces cron (every minute) runs the job: it
//    cancels each subscription that has not ended and expires the open
//    Checkout pages, also after a restart. A Checkout request that started
//    before the delete can create a page after the first check, so the job
//    checks again for an hour. This action does not call Stripe after the
//    commit, so a slow Stripe answer cannot make a finished delete time out.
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

    if (call) {
      for (const customerId of stripeCustomerIds) {
        if ((await listSubscriptions(call, customerId)).some(renews)) {
          throw ctx.error("SUBSCRIPTION_ACTIVE", "Cancel the subscription on the Billing page first.");
        }
      }
    }

    const deleted = await ctx.runMutation<Result & { cleanupId: string | null }>(
      "_deleteWorkspaceData",
      call ? { orgId: args.orgId, checkedCustomerIds: stripeCustomerIds } : { orgId: args.orgId },
    );
    return { ok: deleted.ok, projects: deleted.projects, tasks: deleted.tasks };
  },
});
