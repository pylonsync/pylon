import { mutation, v } from "@pylonsync/functions";
import { lockOrder } from "../lib/order-lock";
import { emailMatchesOwner } from "../lib/owner";
import { canFulfill } from "../lib/shop";

// fulfillOrder — owner-only. Marks a paid or reserved order fulfilled
// (shipped). Stock already came off the shelf at order time, so nothing else
// changes. An order awaiting payment, or one that was cancelled, is refused.
export default mutation<{ orderId: string }, { ok: boolean }>({
  auth: "user",
  args: { orderId: v.id("Order") },
  async handler(ctx, args) {
    const me = await ctx.db.get("User", ctx.auth.userId);
    if (!emailMatchesOwner(me?.email as string | undefined, ctx.env.PYLON_OWNER_EMAIL)) {
      throw ctx.error("POLICY_DENIED", "Only the owner can manage orders.");
    }
    const order = await lockOrder(ctx, args.orderId);
    if (order.status === "fulfilled") return { ok: true };
    if (!canFulfill(order.status)) {
      throw ctx.error(
        "INVALID_ARGS",
        order.status === "cancelled"
          ? "This order was cancelled. A cancelled order cannot be fulfilled."
          : "This order is not paid yet. Fulfill it after the payment arrives.",
      );
    }
    // Order denies client writes. The owner check above is the gate.
    await ctx.db.unsafe.update("Order", args.orderId, { status: "fulfilled" });
    return { ok: true };
  },
});
