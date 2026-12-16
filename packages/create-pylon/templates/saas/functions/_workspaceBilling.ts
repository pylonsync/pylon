import { query, v } from "@pylonsync/functions";

// Internal: the Stripe customer of a workspace, for deleteWorkspace.
// `stripeCustomerId` is serverOnly, so clients never read it.
export default query<{ orgId: string }, { stripeCustomerId: string | null }>({
  internal: true,
  args: { orgId: v.string() },
  async handler(ctx, args) {
    await ctx.requireMember(args.orgId, { role: ["owner"] });
    const org = (await ctx.db.unsafe.get("Org", args.orgId)) as { stripeCustomerId?: string | null } | null;
    if (!org) throw ctx.error("NOT_FOUND", "The workspace does not exist.");
    return { stripeCustomerId: org.stripeCustomerId ?? null };
  },
});
