import { mutation, v } from "@pylonsync/functions";
import { BATCH, lockOrderGroup } from "../lib/order-lock";
import { addToSalesTotal } from "../lib/sales-total";

// markGroupPaid — flip a cart's order lines from "pending" to "paid" once Stripe
// confirms the payment. Called only by the stripeWebhook action (internal), and
// idempotent: it only touches rows still "pending", so a re-delivered webhook
// (Stripe retries) is a no-op. Stock was already held at checkout, so nothing
// else changes here.
export default mutation<{ orderGroupId: string }, { ok: boolean; updated: number }>({
  internal: true,
  args: { orderGroupId: v.string() },
  async handler(ctx, args) {
    await lockOrderGroup(ctx, args.orderGroupId);
    let updated = 0;
    let units = 0;
    let cents = 0;
    // Each pass marks the lines it read as paid, so the next query returns the
    // rest. Stop on an empty answer only: the server can return fewer than BATCH.
    for (;;) {
      const lines = (await ctx.db.unsafe.query("Order", {
        orderGroupId: args.orderGroupId,
        status: "pending",
        $limit: BATCH,
      })) as unknown as { id: string; qty: number; unitPriceCents: number }[];
      if (lines.length === 0) break;
      // Order denies client writes. This mutation is internal; the webhook's
      // signature check is the gate.
      for (const line of lines) {
        await ctx.db.unsafe.update("Order", line.id, { status: "paid" });
        units += line.qty;
        cents += line.qty * line.unitPriceCents;
      }
      updated += lines.length;
    }
    await addToSalesTotal(ctx, units, cents);
    return { ok: true, updated };
  },
});
