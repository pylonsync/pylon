import { query, v } from "@pylonsync/functions";
import { _pylonStripeFindByCustomerId as findByCustomerId } from "../lib/billing";

type Args = { entity: string; stripeCustomerId: string };
type Handler = (ctx: unknown, args: Args) => Promise<{ id: string } | null>;

// Internal: the billing plugin's webhook calls this to find the workspace of
// a Stripe customer. The plugin's handler reads Org.stripeCustomerId, which
// holds only the last customer of a workspace. Two first Checkouts at the
// same time can create two customers (see _pylonStripeSetCustomerId), so
// this function also reads OrgStripeCustomer. The webhook then records the
// subscriptions of an earlier customer, and the owner can cancel them on the
// Billing page.
export default query<Args, { id: string } | null>({
  internal: true,
  args: { entity: v.string(), stripeCustomerId: v.string() },
  async handler(ctx, args) {
    const found = await (findByCustomerId as { handler: Handler }).handler(ctx, args);
    if (found || args.entity !== "Org") return found;
    const [recorded] = await ctx.db.unsafe.query("OrgStripeCustomer", {
      customerId: args.stripeCustomerId,
      $limit: 1,
    });
    if (!recorded) return null;
    return (await ctx.db.unsafe.get("Org", String(recorded.orgId))) as { id: string } | null;
  },
});
