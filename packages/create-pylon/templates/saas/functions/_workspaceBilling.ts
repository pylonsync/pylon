import { query, v } from "@pylonsync/functions";
import { workspaceCustomerIds } from "../lib/workspace-billing";

// Internal: every Stripe customer of a workspace, for deleteWorkspace.
// The customer ids are serverOnly, so clients never read them.
export default query<{ orgId: string }, { stripeCustomerIds: string[] }>({
  internal: true,
  args: { orgId: v.string() },
  async handler(ctx, args) {
    await ctx.requireMember(args.orgId, { role: ["owner"] });
    if (!(await ctx.db.unsafe.get("Org", args.orgId))) {
      throw ctx.error("NOT_FOUND", "The workspace does not exist.");
    }
    return { stripeCustomerIds: await workspaceCustomerIds(ctx, args.orgId) };
  },
});
