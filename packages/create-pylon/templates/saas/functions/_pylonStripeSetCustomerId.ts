import { mutation, v } from "@pylonsync/functions";
import { _pylonStripeSetCustomerId as setCustomerId } from "../lib/billing";
import { lockBilling } from "../lib/workspace-billing";

type Args = { entity: string; id: string; stripeCustomerId: string };
type Handler = (ctx: unknown, args: Args) => Promise<unknown>;

// Internal: the billing plugin calls this when a first Checkout creates the
// Stripe customer of a workspace. It runs the plugin's handler, which sets
// Org.stripeCustomerId, and it records the customer in OrgStripeCustomer.
//
// Two first Checkouts at the same time can each create a customer, and the
// Org row keeps only the last one. deleteWorkspace reads OrgStripeCustomer
// to find every customer. This mutation and _deleteWorkspaceData take the
// same lock, so a customer is recorded before the workspace is deleted, or
// the Checkout fails with NOT_FOUND.
export default mutation<Args, unknown>({
  internal: true,
  args: { entity: v.string(), id: v.string(), stripeCustomerId: v.string() },
  async handler(ctx, args) {
    const plugin = (setCustomerId as { handler: Handler }).handler;
    if (args.entity !== "Org") return plugin(ctx, args);
    await lockBilling(ctx, args.id);
    if (!(await ctx.db.unsafe.get("Org", args.id))) {
      throw ctx.error("NOT_FOUND", "The workspace does not exist.");
    }
    const result = await plugin(ctx, args);
    await ctx.db.unsafe.insert("OrgStripeCustomer", {
      orgId: args.id,
      customerId: args.stripeCustomerId,
      createdAt: new Date().toISOString(),
    });
    return result;
  },
});
