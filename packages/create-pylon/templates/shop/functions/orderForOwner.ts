import { query, v } from "@pylonsync/functions";
import { emailMatchesOwner } from "../lib/owner";
import type { OrderResult, OrderRow } from "../lib/shop";

// orderForOwner — one order line by id, with the customer's details. The
// dashboard reads it when the order in its sheet or cancel dialog is no
// longer in the loaded rows, so those show its current status. Owner-only,
// like ordersForOwner.
export default query({
  auth: "user",
  args: { orderId: v.string() },
  async handler(ctx, args): Promise<OrderResult> {
    const me = await ctx.db.get("User", ctx.auth.userId);
    const email = (me?.email as string | undefined) ?? null;
    if (!emailMatchesOwner(email, ctx.env.PYLON_OWNER_EMAIL)) {
      return { authorized: false };
    }
    // Order denies all client reads. The owner check above is the gate.
    const row = await ctx.db.unsafe.get("Order", args.orderId);
    return { authorized: true, order: (row as OrderRow | null) ?? null };
  },
});
