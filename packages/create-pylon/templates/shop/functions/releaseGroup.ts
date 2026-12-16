import { mutation, v } from "@pylonsync/functions";
import { lockOrderGroup, lockProducts, pendingLines, restoreStock } from "../lib/order-lock";

// releaseGroup — return a cart's held stock to the shelf and mark its lines
// "cancelled". Called when a Stripe Checkout Session expires or its payment
// fails (via the webhook), or when checkout itself couldn't open the session.
// Internal + idempotent: it only acts on rows still "pending" (stock still
// held), so it never double-restores. The Product.stock bump syncs to every
// open grid, so "Sold out" can flip back to "N left" live.
export default mutation<{ orderGroupId: string }, { ok: boolean; restored: number }>({
  internal: true,
  args: { orderGroupId: v.string() },
  async handler(ctx, args) {
    await lockOrderGroup(ctx, args.orderGroupId);
    const lines = await pendingLines(ctx, args.orderGroupId);
    await lockProducts(
      ctx,
      lines.map((line) => line.productSlug),
    );
    let restored = 0;
    for (const line of lines) {
      await restoreStock(ctx, line.productSlug, line.qty);
      // Order denies client writes. This mutation is internal; its callers
      // (the webhook and checkout) are the gate.
      await ctx.db.unsafe.update("Order", line.id, { status: "cancelled" });
      restored += line.qty;
    }
    return { ok: true, restored };
  },
});
