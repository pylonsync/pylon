import { mutation, v } from "@pylonsync/functions";
import { lockOrder, lockProducts, restoreStock } from "../lib/order-lock";
import { emailMatchesOwner } from "../lib/owner";
import { canCancel } from "../lib/shop";
import { addToSalesTotal, salesChange } from "../lib/sales-total";

// cancelOrder — owner-only. Marks the order cancelled AND returns its units to
// stock: the Product.stock bump syncs to every open grid, so "N left" ticks
// back up (and a sold-out item can come back) live.
export default mutation<{ orderId: string }, { ok: boolean }>({
  auth: "user",
  args: { orderId: v.id("Order") },
  async handler(ctx, args) {
    const me = await ctx.db.get("User", ctx.auth.userId);
    if (!emailMatchesOwner(me?.email as string | undefined, ctx.env.PYLON_OWNER_EMAIL)) {
      throw ctx.error("POLICY_DENIED", "Only the owner can manage orders.");
    }
    // The cart lock stops the webhook's releaseGroup from returning the same
    // units while this runs. The status is read again under the lock.
    const order = await lockOrder(ctx, args.orderId);
    if (!canCancel(order.status)) return { ok: true };

    await lockProducts(ctx, [order.productSlug]);
    const change = salesChange(order, order.status, "cancelled");
    // Order denies client writes. The owner check above is the gate.
    await ctx.db.unsafe.update("Order", args.orderId, { status: "cancelled" });
    await restoreStock(ctx, order.productSlug, order.qty);
    await addToSalesTotal(ctx, change.units, change.cents);
    return { ok: true };
  },
});
